//! Sessions open when ref-server stopped, offered back on the next start.
//!
//!   running  broadcaster ──observe──► last-open.json [offer ++ live: {id, kind}] + viewed
//!            foreground Attach ──note_viewed──► viewed (last session opened in front)
//!   stop     shutdown_all ──freeze (before abort)──► same file, then no more writes; once the
//!            sessions are saved the lock is released for the next ref-server
//!   crash    the last observe stays
//!   start    claim last-open.lock ─► read ─► drop live / missing / closed ─► offer
//!            file or store unreadable ─► no tracking, the file waits for the next start
//!            accept ─► resume::load_suspended + resume_by_kind (RestartCause::Stopped)
//!            ignore, or any session going live ─► offer dropped
//!
//! The file is not written while an accepted offer is being restored, so a stop in between offers
//! all of it again.
//!
//! Lock order: `LastOpen.tracker` -> `Hub` sessions / conns -> `Conn.st` / `Session.state`. Never
//! call into `LastOpen` while holding one of the latter.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ref_proto::{ERR_NO_RESTORE_OFFER, RestoreCandidate, RestoreOffer, SessionInfo};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::ApiError;
use crate::hub::Hub;
use crate::update::resume::{self, RestartCause, ResumeKind, SuspendedSession};
use crate::util::{lock, write_atomic};

const FILE: &str = "last-open.json";
const LOCK_FILE: &str = "last-open.lock";
const NOTHING_TO_RESTORE: &str = "Nothing to restore.";

/// One open session as written to the file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct OpenSession {
    id: String,
    #[serde(default)]
    kind: ResumeKind,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct LastOpenFile {
    #[serde(default)]
    sessions: Vec<OpenSession>,
    /// The session a frontend last attached in the foreground.
    #[serde(default)]
    viewed: Option<String>,
}

struct Offered {
    entry: OpenSession,
    info: SessionInfo,
}

/// Present only in the ref-server holding `last-open.lock` after `start`.
struct Tracker {
    _lock: File,
    path: PathBuf,
    offer: Vec<Offered>,
    viewed: Option<String>,
    /// What the file holds; `None` until a write succeeds.
    written: Option<LastOpenFile>,
    /// An accepted offer is being restored: the file keeps it until the restore ends.
    restoring: bool,
    /// Set by `freeze`: the shutdown snapshot must not be overwritten by post-abort states.
    frozen: bool,
}

impl Tracker {
    /// Writes the open sessions, unless the file holds them already or must be left alone.
    fn sync(&mut self, hub: &Hub) {
        if self.frozen || self.restoring {
            return;
        }
        let current = LastOpenFile {
            sessions: snapshot(hub, &self.offer),
            viewed: self.viewed.clone(),
        };
        if self.written.as_ref() == Some(&current) {
            return;
        }
        match write(&self.path, &current) {
            Ok(()) => self.written = Some(current),
            Err(e) => tracing::warn!("cannot write {}: {e}", self.path.display()),
        }
    }
}

/// Owned by `Hub`; does nothing until `start` claims the file, so never in tests of other modules,
/// in `--mock` or in a second instance.
#[derive(Default)]
pub(crate) struct LastOpen {
    tracker: Mutex<Option<Tracker>>,
}

impl LastOpen {
    /// Called by the session broadcaster after the live sessions or their infos changed.
    pub(crate) fn observe(&self, hub: &Hub) {
        if let Some(tracker) = lock(&self.tracker).as_mut() {
            tracker.sync(hub);
        }
    }

    /// Records what is open before shutdown aborts the runs, then stops writing.
    pub(crate) fn freeze(&self, hub: &Hub) {
        if let Some(tracker) = lock(&self.tracker).as_mut() {
            tracker.sync(hub);
            tracker.frozen = true;
        }
    }

    /// Gives up the lock once nothing writes the file anymore, so the next ref-server can claim
    /// it while this one is still closing.
    pub(crate) fn release(&self) {
        *lock(&self.tracker) = None;
    }

    /// A frontend opened `session_id` in the foreground; the following `observe` writes it.
    pub(crate) fn note_viewed(&self, session_id: &str) {
        if let Some(tracker) = lock(&self.tracker).as_mut() {
            tracker.viewed = Some(session_id.to_string());
        }
    }

    /// Drops the offer because a session went live.
    pub(crate) fn dismiss(&self, hub: &Hub) {
        let mut guard = lock(&self.tracker);
        let Some(tracker) = guard.as_mut().filter(|t| !t.offer.is_empty()) else {
            return;
        };
        tracker.offer.clear();
        hub.broadcast_restore_offer(None, Vec::new());
    }

    /// Runs `send` with the offer while it cannot change, so a connection gets its Hello result
    /// and the offer broadcasts in order.
    pub(crate) fn send_with_offer(&self, send: impl FnOnce(Option<RestoreOffer>)) {
        let guard = lock(&self.tracker);
        let offer = guard
            .as_ref()
            .and_then(|t| proto_offer(&t.offer, t.viewed.as_ref()));
        send(offer);
    }

    /// Offers the sessions of `file` that are stored, open and not live. Filtering under the mutex
    /// means a session going live meanwhile is either filtered out here or dismisses the offer.
    fn install(
        &self,
        hub: &Hub,
        claimed: File,
        path: PathBuf,
        file: LastOpenFile,
        infos: Vec<SessionInfo>,
    ) {
        let mut guard = lock(&self.tracker);
        let offer: Vec<Offered> = file
            .sessions
            .into_iter()
            .filter(|entry| hub.session(&entry.id).is_none())
            .filter_map(|entry| {
                let info = infos
                    .iter()
                    .find(|i| i.id == entry.id && i.closed_at.is_none())?
                    .clone();
                Some(Offered { entry, info })
            })
            .collect();
        let viewed = file
            .viewed
            .filter(|id| offer.iter().any(|o| o.entry.id == *id));

        let mut tracker = Tracker {
            _lock: claimed,
            path,
            offer,
            viewed,
            written: None,
            restoring: false,
            frozen: false,
        };
        tracker.sync(hub);
        // Connections accepted before now got no offer in their Hello result.
        if let Some(offer) = proto_offer(&tracker.offer, tracker.viewed.as_ref()) {
            hub.broadcast_restore_offer(Some(offer), Vec::new());
        }
        *guard = Some(tracker);
    }

    /// Removes the offer to answer it; `None` when there is none. With `restoring`, the file is
    /// left alone until `finish_answer`.
    fn take_offer(&self, restoring: bool) -> Option<Vec<Offered>> {
        let mut guard = lock(&self.tracker);
        let tracker = guard.as_mut().filter(|t| !t.offer.is_empty())?;
        tracker.restoring = restoring;
        Some(std::mem::take(&mut tracker.offer))
    }

    /// Writes the outcome of an answer and tells every frontend.
    fn finish_answer(&self, hub: &Hub, restored_ids: Vec<String>) {
        let mut guard = lock(&self.tracker);
        if let Some(tracker) = guard.as_mut() {
            tracker.restoring = false;
            tracker.sync(hub);
        }
        hub.broadcast_restore_offer(None, restored_ids);
    }
}

/// Claims the file and offers what the last ref-server left in it. Called after the update
/// restore, so the sessions that brought back are not offered again. When the file or the
/// stored sessions cannot be read, nothing is tracked and the lock is given up: writing the
/// file then would drop the sessions the next start should offer.
pub async fn start(hub: &Arc<Hub>) {
    let Ok(_edit) = hub.update.session_edit() else { return };
    if hub.shutdown.is_cancelled() || !hub.update.last_open_allowed() { return; }
    let Some(state_dir) = hub.opts.state_dir.as_deref() else {
        return;
    };
    let Some(claimed) = claim(state_dir) else {
        return;
    };
    let path = state_dir.join(FILE);
    let file = match read(&path) {
        Ok(file) => file,
        Err(e) => {
            tracing::warn!(
                "cannot read {}: {e}; not tracking the open sessions",
                path.display()
            );
            return;
        }
    };

    let ids: Vec<String> = file.sessions.iter().map(|s| s.id.clone()).collect();
    let store = hub.store.clone();
    let infos = tokio::task::spawn_blocking(move || store.infos(ids))
        .await
        .map_err(|e| e.to_string())
        .flatten();
    if hub.shutdown.is_cancelled() || !hub.update.last_open_allowed() { return; }
    match infos {
        Ok(infos) => hub.last_open.install(hub, claimed, path, file, infos),
        Err(e) => tracing::warn!(
            "loading the stored sessions failed: {e}; not tracking the open sessions"
        ),
    }
}

/// `Request::AnswerRestore`: restores the offered sessions (`accept`) or drops the offer. A
/// session that cannot be restored is listed in `failed` and does not affect the others.
pub(crate) async fn answer(hub: &Arc<Hub>, accept: bool) -> Result<Value, ApiError> {
    if hub.shutdown.is_cancelled() || !hub.update.last_open_allowed() {
        return Err(ApiError::from("Stopped sessions cannot be restored until the update handoff is verified."));
    }
    let Some(offer) = hub.last_open.take_offer(accept) else {
        return Err(ApiError::coded(ERR_NO_RESTORE_OFFER, NOTHING_TO_RESTORE));
    };
    let to_restore = if accept { offer } else { Vec::new() };

    let mut restored_ids = Vec::new();
    let mut failed = Vec::new();
    for Offered { entry, info } in to_restore {
        let id = entry.id.clone();
        let suspended = SuspendedSession {
            id: entry.id,
            queue: Vec::new(),
            kind: entry.kind,
        };
        match resume::load_suspended(hub, suspended).await {
            Ok((session, kind)) => {
                resume::resume_by_kind(hub, &session, kind, RestartCause::Stopped);
                restored_ids.push(id);
            }
            Err(e) => {
                tracing::warn!(session = %id, "cannot restore the session: {e}");
                failed.push(json!({ "session_id": id, "name": info.name, "error": e }));
            }
        }
    }

    // After the restore: frontends can attach the restored sessions right away.
    hub.last_open.finish_answer(hub, restored_ids.clone());
    Ok(json!({ "restored_ids": restored_ids, "failed": failed }))
}

/// Locks `last-open.lock`; `None` when another ref-server holds it or it is unusable. The kernel
/// releases the lock with the process.
fn claim(state_dir: &Path) -> Option<File> {
    let path = state_dir.join(LOCK_FILE);
    let opened = std::fs::create_dir_all(state_dir).and_then(|()| {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
    });
    let file = match opened {
        Ok(file) => file,
        Err(e) => {
            tracing::warn!("cannot open {}: {e}", path.display());
            return None;
        }
    };
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(TryLockError::WouldBlock) => {
            tracing::info!("another ref-server tracks open sessions");
            None
        }
        Err(TryLockError::Error(e)) => {
            tracing::warn!("cannot lock {}: {e}", path.display());
            None
        }
    }
}

/// The content of the file: empty when it is missing or corrupt. Any other read error is
/// returned for the caller to leave the file alone.
fn read(path: &Path) -> io::Result<LastOpenFile> {
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LastOpenFile::default()),
        Err(e) => return Err(e),
    };
    Ok(serde_json::from_slice(&raw).unwrap_or_else(|e| {
        tracing::warn!("ignoring corrupt {}: {e}", path.display());
        LastOpenFile::default()
    }))
}

fn write(path: &Path, file: &LastOpenFile) -> io::Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(file)?, true)
}

/// The offered sessions followed by the live ones.
fn snapshot(hub: &Hub, offer: &[Offered]) -> Vec<OpenSession> {
    let offered = offer.iter().map(|o| o.entry.clone());
    let live = hub.sessions().into_iter().filter_map(|s| {
        let st = s.lock();
        (!st.closed).then(|| OpenSession {
            id: s.id.clone(),
            kind: resume::infer_resume_kind(&st),
        })
    });
    offered.chain(live).collect()
}

/// The offer as frontends see it, the same for every connection; `None` when nothing is offered.
fn proto_offer(offer: &[Offered], viewed: Option<&String>) -> Option<RestoreOffer> {
    if offer.is_empty() {
        return None;
    }
    let sessions = offer
        .iter()
        .map(|o| RestoreCandidate {
            info: o.info.clone(),
            interrupted: o.entry.kind != ResumeKind::None,
        })
        .collect();
    // A frontend may have opened an already live session since.
    let viewed = viewed
        .filter(|id| offer.iter().any(|o| o.entry.id == **id))
        .cloned();
    Some(RestoreOffer { sessions, viewed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HubOptions;
    use crate::hub::Conn;
    use crate::ops::CreateOpts;
    use crate::session::{PendingPerm, Session, new_message, user_message};
    use crate::update::resume::{UpdateResume, restore_after_update, write_resume};
    use ref_config::Config;
    use ref_proto::{
        MessageSource, Part, PermissionRequest, Request, Role, ServerFrame, SessionStatus,
        ToolState, now_ms,
    };
    use std::time::{Duration, Instant};

    fn temp_dir(name: &str) -> PathBuf {
        let name = format!("ref-last-open-{name}-{}", crate::util::random_hex(6));
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A server on `dir`.
    fn hub_in(dir: &Path) -> Arc<Hub> {
        let mut opts = HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(dir.join("state"));
        opts.config_loader = Arc::new(|_| Config::default());
        Hub::new(opts)
    }

    /// Shuts `old` down, which releases its lock, then starts the next server on `dir`.
    async fn restart(old: &Arc<Hub>, dir: &Path) -> Arc<Hub> {
        crate::ops::shutdown_all(old).await;
        let hub = hub_in(dir);
        start(&hub).await;
        hub
    }

    /// A live session with one prompt, saved to the store.
    async fn open_session(hub: &Arc<Hub>, dir: &Path) -> Arc<Session> {
        let create = CreateOpts {
            cwd: dir.to_string_lossy().to_string(),
            agent: None,
            model: None,
            name: None,
            unique_suffix: false,
            parent: None,
            must_report: false,
            goal: None,
        };
        let s = crate::ops::create_session(hub, create).await.unwrap();
        let prompt = user_message(MessageSource::Human, "hello".into(), vec![]);
        s.lock().messages.push(prompt);
        save(hub, &s);
        s
    }

    /// A session that is in the store only.
    async fn stored_session(hub: &Arc<Hub>, dir: &Path) -> Arc<Session> {
        let s = open_session(hub, dir).await;
        hub.remove_session(&s.id);
        s
    }

    fn save(hub: &Hub, s: &Session) {
        crate::ops::persist(hub, s);
        hub.store.flush().unwrap();
    }

    fn file_path(dir: &Path) -> PathBuf {
        dir.join("state").join(FILE)
    }

    /// Writes the file an earlier server left behind.
    fn leave_file(dir: &Path, sessions: &[(&str, ResumeKind)]) {
        let sessions = sessions
            .iter()
            .map(|(id, kind)| OpenSession {
                id: id.to_string(),
                kind: kind.clone(),
            })
            .collect();
        let file = LastOpenFile {
            sessions,
            viewed: None,
        };
        write(&file_path(dir), &file).unwrap();
    }

    fn written(dir: &Path) -> Vec<(String, ResumeKind)> {
        let file = read(&file_path(dir)).unwrap();
        file.sessions.into_iter().map(|s| (s.id, s.kind)).collect()
    }

    async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        const TIMEOUT: Duration = Duration::from_secs(5);
        const POLL: Duration = Duration::from_millis(10);
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < TIMEOUT, "timed out waiting for {what}");
            tokio::time::sleep(POLL).await;
        }
    }

    fn offer_of(hub: &Hub) -> Option<RestoreOffer> {
        let mut current = None;
        hub.last_open.send_with_offer(|offer| current = offer);
        current
    }

    /// Offered ids with whether each was interrupted.
    fn offered(hub: &Hub) -> Vec<(String, bool)> {
        let sessions = offer_of(hub).map(|o| o.sessions).unwrap_or_default();
        sessions
            .into_iter()
            .map(|c| (c.info.id, c.interrupted))
            .collect()
    }

    fn frontend(hub: &Hub) -> Arc<Conn> {
        let conn = hub.add_conn();
        {
            let mut st = conn.lock();
            st.hello = true;
            st.frontend = true;
        }
        conn
    }

    async fn attach_front(hub: &Arc<Hub>, conn: &Arc<Conn>, session_id: &str) {
        let request = Request::Attach {
            session_id: session_id.into(),
            foreground: true,
            limit: None,
            goal: None,
        };
        crate::api::handle(hub, conn, request).await.unwrap();
    }

    /// The `RestoreOffer` frames queued for `conn`: whether an offer is left, and the restored ids.
    fn restore_frames(conn: &Conn) -> Vec<(bool, Vec<String>)> {
        conn.out
            .drain()
            .into_iter()
            .filter_map(|frame| match frame {
                ServerFrame::RestoreOffer {
                    offer,
                    restored_ids,
                } => Some((offer.is_some(), restored_ids)),
                _ => None,
            })
            .collect()
    }

    fn running_tool() -> Part {
        Part::Tool {
            call_id: "call_1".into(),
            name: "bash".into(),
            purpose: "long command".into(),
            input: json!({ "command": "sleep 30" }),
            raw_input: r#"{"command":"sleep 30"}"#.into(),
            state: ToolState::Running,
            output: None,
            meta: None,
            images: vec![],
            time: 0,
            time_end: None,
            run_at: None,
            provider_data: None,
        }
    }

    #[tokio::test]
    async fn observe_writes_live_kinds_and_skips_closed() {
        let dir = temp_dir("observe");
        let hub = hub_in(&dir);
        start(&hub).await;
        let idle = open_session(&hub, &dir).await;
        let busy = open_session(&hub, &dir).await;
        let waiting = open_session(&hub, &dir).await;
        let closed = open_session(&hub, &dir).await;
        busy.lock().info.status = SessionStatus::Busy;
        {
            let mut st = waiting.lock();
            st.info.status = SessionStatus::WaitingPermission;
            st.perms.push(PendingPerm {
                request: PermissionRequest {
                    session_id: waiting.id.clone(),
                    message_id: "msg_p".into(),
                    call_id: "call_p".into(),
                    tool: "bash".into(),
                    purpose: "run tests".into(),
                    input: json!({}),
                    time: 0,
                    preview: None,
                },
                tx: None,
            });
        }
        closed.lock().closed = true;

        hub.last_open.observe(&hub);

        let reprompt = ResumeKind::Reprompt {
            wait_kind: "permission".into(),
            detail: "bash".into(),
        };
        let mut expected = vec![
            (idle.id.clone(), ResumeKind::None),
            (busy.id.clone(), ResumeKind::Continue),
            (waiting.id.clone(), reprompt),
        ];
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(written(&dir), expected);

        std::fs::remove_file(file_path(&dir)).unwrap();
        hub.last_open.observe(&hub);
        assert!(!file_path(&dir).exists(), "rewritten without a change");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn broadcaster_observes_the_open_sessions() {
        let dir = temp_dir("broadcaster");
        let hub = hub_in(&dir);
        start(&hub).await;
        let s = open_session(&hub, &dir).await;

        // Going live marks the sessions dirty; the broadcaster observes once debounced.
        wait_until("the broadcaster to write the file", || {
            written(&dir) == vec![(s.id.clone(), ResumeKind::None)]
        })
        .await;

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn freeze_captures_kinds_before_abort() {
        let dir = temp_dir("freeze");
        let hub = hub_in(&dir);
        start(&hub).await;
        let s = open_session(&hub, &dir).await;
        let prompt = user_message(MessageSource::Human, "work".into(), vec![]);
        crate::engine::submit(&hub, &s, prompt);

        crate::ops::shutdown_all(&hub).await;
        assert_eq!(s.lock().info.status, SessionStatus::Idle);
        hub.last_open.observe(&hub);

        assert_eq!(written(&dir), vec![(s.id.clone(), ResumeKind::Continue)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn shutdown_releases_the_lock_for_the_next_server() {
        let dir = temp_dir("release");
        let hub = hub_in(&dir);
        start(&hub).await;
        let s = open_session(&hub, &dir).await;
        let state_dir = dir.join("state");
        assert!(claim(&state_dir).is_none(), "held while the server runs");

        crate::ops::shutdown_all(&hub).await;

        assert!(
            claim(&state_dir).is_some(),
            "released once the sessions are saved"
        );
        assert_eq!(written(&dir), vec![(s.id.clone(), ResumeKind::None)]);
        std::fs::remove_file(file_path(&dir)).unwrap();
        hub.last_open.observe(&hub);
        assert!(!file_path(&dir).exists(), "written after the release");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn start_filters_live_missing_and_closed() {
        let dir = temp_dir("filter");
        let hub = hub_in(&dir);
        let live = open_session(&hub, &dir).await;
        let closed = stored_session(&hub, &dir).await;
        closed.lock().info.closed_at = Some(now_ms());
        save(&hub, &closed);
        let open = stored_session(&hub, &dir).await;
        leave_file(
            &dir,
            &[
                (live.id.as_str(), ResumeKind::Continue),
                ("ses_missing", ResumeKind::Continue),
                (closed.id.as_str(), ResumeKind::Continue),
                (open.id.as_str(), ResumeKind::Continue),
            ],
        );

        start(&hub).await;

        assert_eq!(offered(&hub), vec![(open.id.clone(), true)]);
        let expected = vec![
            (open.id.clone(), ResumeKind::Continue),
            (live.id.clone(), ResumeKind::None),
        ];
        assert_eq!(written(&dir), expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unreadable_file_is_left_alone() {
        let dir = temp_dir("unreadable");
        let hub = hub_in(&dir);
        // A directory in the place of the file cannot be read as one, on any platform.
        std::fs::create_dir_all(file_path(&dir)).unwrap();

        start(&hub).await;

        assert!(lock(&hub.last_open.tracker).is_none());
        open_session(&hub, &dir).await;
        hub.last_open.observe(&hub);
        assert!(file_path(&dir).is_dir());
        assert!(
            claim(&dir.join("state")).is_some(),
            "the lock is given up as well"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn failed_store_lookup_leaves_the_file_alone() {
        let dir = temp_dir("store-closed");
        let hub = hub_in(&dir);
        let old = stored_session(&hub, &dir).await;
        leave_file(&dir, &[(old.id.as_str(), ResumeKind::Continue)]);
        let before = std::fs::read(file_path(&dir)).unwrap();
        // A closed store fails every lookup.
        hub.store.close().unwrap();

        start(&hub).await;

        assert!(lock(&hub.last_open.tracker).is_none());
        assert_eq!(std::fs::read(file_path(&dir)).unwrap(), before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn second_tracker_cannot_claim_the_lock() {
        let dir = temp_dir("lock");
        let first = claim(&dir);
        assert!(first.is_some());
        assert!(claim(&dir).is_none());

        drop(first);
        assert!(claim(&dir).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn insert_session_dismisses_offer_and_broadcasts() {
        let dir = temp_dir("dismiss");
        let hub = hub_in(&dir);
        let old = stored_session(&hub, &dir).await;
        leave_file(&dir, &[(old.id.as_str(), ResumeKind::None)]);
        start(&hub).await;
        let conn = frontend(&hub);

        let new = open_session(&hub, &dir).await;

        assert_eq!(restore_frames(&conn), vec![(false, vec![])]);
        assert!(offer_of(&hub).is_none());
        hub.last_open.observe(&hub);
        assert_eq!(written(&dir), vec![(new.id.clone(), ResumeKind::None)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn answer_accept_restores_with_stopped_reminder() {
        let dir = temp_dir("accept");
        let hub = hub_in(&dir);
        let idle = stored_session(&hub, &dir).await;
        let busy = stored_session(&hub, &dir).await;
        let call = new_message(Role::Assistant, MessageSource::Human, vec![running_tool()]);
        let call_message_id = call.id.clone();
        busy.lock().messages.push(call);
        save(&hub, &busy);
        leave_file(
            &dir,
            &[
                (idle.id.as_str(), ResumeKind::None),
                (busy.id.as_str(), ResumeKind::Continue),
            ],
        );
        start(&hub).await;

        let reply = answer(&hub, true).await.unwrap();

        assert_eq!(reply["restored_ids"], json!([idle.id, busy.id]));
        assert_eq!(reply["failed"], json!([]));
        {
            let restored = hub.session(&busy.id).unwrap();
            let st = restored.lock();
            let last = st.messages.last().unwrap();
            assert_eq!(last.source, MessageSource::Reminder);
            assert!(last.raw_text().starts_with("[Reminder] ref-server stopped"));
            assert!(st.run.is_some());
            let call = &st.messages[st.find_message(&call_message_id).unwrap()];
            assert!(matches!(
                call.parts[0],
                Part::Tool {
                    state: ToolState::Cancelled,
                    ..
                }
            ));
        }
        {
            let restored = hub.session(&idle.id).unwrap();
            let st = restored.lock();
            assert_eq!(st.messages.len(), 1);
            assert!(st.run.is_none());
        }
        let again = answer(&hub, true).await.unwrap_err();
        assert_eq!(again.code, Some(ERR_NO_RESTORE_OFFER));

        crate::ops::shutdown_all(&hub).await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn answer_accept_reports_failed_sessions() {
        let dir = temp_dir("failed");
        let hub = hub_in(&dir);
        let gone = stored_session(&hub, &dir).await;
        let kept = stored_session(&hub, &dir).await;
        leave_file(
            &dir,
            &[
                (gone.id.as_str(), ResumeKind::None),
                (kept.id.as_str(), ResumeKind::None),
            ],
        );
        start(&hub).await;
        hub.store.delete(&gone.id).unwrap();

        let reply = answer(&hub, true).await.unwrap();

        assert_eq!(reply["restored_ids"], json!([kept.id]));
        let failed = &reply["failed"][0];
        assert_eq!(failed["session_id"], json!(gone.id));
        assert_eq!(failed["name"], json!(gone.lock().info.name));
        let error = failed["error"].as_str().unwrap();
        assert!(error.contains("not found"), "{error}");
        assert!(hub.session(&kept.id).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn answer_ignore_keeps_history_and_clears_file() {
        let dir = temp_dir("ignore");
        let hub = hub_in(&dir);
        let old = stored_session(&hub, &dir).await;
        leave_file(&dir, &[(old.id.as_str(), ResumeKind::Continue)]);
        start(&hub).await;
        let conn = frontend(&hub);

        let reply = answer(&hub, false).await.unwrap();

        assert_eq!(reply, json!({ "restored_ids": [], "failed": [] }));
        assert_eq!(restore_frames(&conn), vec![(false, vec![])]);
        assert!(hub.session(&old.id).is_none());
        assert!(written(&dir).is_empty());
        assert_eq!(hub.store.infos(vec![old.id.clone()]).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn file_keeps_the_offer_until_the_restore_ends() {
        let dir = temp_dir("restoring");
        let hub = hub_in(&dir);
        let old = stored_session(&hub, &dir).await;
        leave_file(&dir, &[(old.id.as_str(), ResumeKind::Continue)]);
        start(&hub).await;

        assert!(hub.last_open.take_offer(true).is_some());
        open_session(&hub, &dir).await;
        hub.last_open.observe(&hub);
        hub.last_open.freeze(&hub);

        assert_eq!(written(&dir), vec![(old.id.clone(), ResumeKind::Continue)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn tracking_resumes_once_the_restore_ends() {
        let dir = temp_dir("restored");
        let hub = hub_in(&dir);
        let old = stored_session(&hub, &dir).await;
        leave_file(&dir, &[(old.id.as_str(), ResumeKind::None)]);
        start(&hub).await;

        answer(&hub, true).await.unwrap();
        let new = open_session(&hub, &dir).await;
        hub.last_open.observe(&hub);

        let mut expected = vec![
            (old.id.clone(), ResumeKind::None),
            (new.id.clone(), ResumeKind::None),
        ];
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(written(&dir), expected);
        crate::ops::shutdown_all(&hub).await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unanswered_offer_survives_two_restarts() {
        let dir = temp_dir("survives");
        let hub = hub_in(&dir);
        let left = stored_session(&hub, &dir).await;
        leave_file(&dir, &[(left.id.as_str(), ResumeKind::Continue)]);
        // Live before `start`, as after a self-update, so it does not dismiss the offer.
        let live = open_session(&hub, &dir).await;
        start(&hub).await;

        let next = restart(&hub, &dir).await;

        let expected = vec![(left.id.clone(), true), (live.id.clone(), false)];
        assert_eq!(offered(&next), expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn failed_update_never_offers_stopped_copy() {
        for (leaf, hold_reader) in [(None, true), (Some("update-resume.claimed"), false),
            (Some("update-resume.pending"), false), (Some("update-resume.json"), false)]
        {
            let dir = temp_dir("blocked-update");
            let hub = hub_in(&dir);
            let s = stored_session(&hub, &dir).await;
            let call = new_message(Role::Assistant, MessageSource::Human, vec![running_tool()]);
            let mid = call.id.clone();
            s.lock().messages.push(call);
            save(&hub, &s);
            let running = || hub.store.load(&s.id).unwrap().messages.iter().any(|m| m.id == mid
                && matches!(m.parts.as_slice(), [Part::Tool { state: ToolState::Running, .. }]));
            assert!(running());
            let kind = if hold_reader { ResumeKind::Continue } else {
                ResumeKind::Reprompt { wait_kind: "question".into(), detail: "confirm".into() }
            };
            leave_file(&dir, &[(&s.id, kind)]);
            let state = dir.join("state");
            let old = std::fs::read(file_path(&dir)).unwrap();
            if let Some(leaf) = leaf {
                std::fs::write(state.join(leaf), b"invalid").unwrap();
            } else {
                write_resume(&state, &UpdateResume {
                    created_at_ms: now_ms(), updated_from: "1".into(), updated_to: ref_proto::APP_VERSION.into(),
                    sessions: vec![SuspendedSession { id: s.id.clone(), queue: vec![], kind: ResumeKind::Continue }],
                    pending_update_tool: None,
                }).unwrap();
            }
            let conn = frontend(&hub);
            let edit = hold_reader.then(|| hub.update.session_edit().unwrap());
            restore_after_update(&hub).await;
            drop(edit);
            start(&hub).await;
            assert!(!hub.update.last_open_allowed() && offer_of(&hub).is_none());
            assert!(lock(&hub.last_open.tracker).is_none());
            assert!(crate::api::handle(&hub, &conn, Request::AnswerRestore { accept: true }).await.is_err());
            assert!(restore_frames(&conn).is_empty() && hub.session(&s.id).is_none());
            assert!(std::fs::read(file_path(&dir)).unwrap() == old && running());
            assert!(state.join(leaf.unwrap_or("update-resume.json")).exists());
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn missed_restore_does_not_consume_an_existing_offer() {
        let dir = temp_dir("existing-offer");
        let hub = hub_in(&dir);
        let s = stored_session(&hub, &dir).await;
        leave_file(&dir, &[(&s.id, ResumeKind::Continue)]);
        restore_after_update(&hub).await; // no update files
        start(&hub).await;
        let old = std::fs::read(file_path(&dir)).unwrap();
        assert!(offer_of(&hub).is_some());
        let _edit = hub.update.session_edit().unwrap();
        restore_after_update(&hub).await;
        for accept in [true, false] {
            assert!(answer(&hub, accept).await.is_err());
            assert!(offer_of(&hub).is_some() && hub.session(&s.id).is_none());
            assert!(std::fs::read(file_path(&dir)).unwrap() == old);
        }
        drop(_edit);
        hub.store.close().unwrap();
        drop(hub);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn update_restore_then_offer_has_no_duplicates() {
        let dir = temp_dir("update");
        let hub = hub_in(&dir);
        let s = stored_session(&hub, &dir).await;
        leave_file(&dir, &[(s.id.as_str(), ResumeKind::None)]);
        let resume = UpdateResume {
            created_at_ms: now_ms(),
            updated_from: "0.2.6".into(),
            updated_to: ref_proto::APP_VERSION.into(),
            sessions: vec![SuspendedSession {
                id: s.id.clone(),
                queue: vec![],
                kind: ResumeKind::None,
            }],
            pending_update_tool: None,
        };
        write_resume(&dir.join("state"), &resume).unwrap();

        restore_after_update(&hub).await;
        start(&hub).await;

        assert!(offer_of(&hub).is_none());
        assert_eq!(written(&dir), vec![(s.id.clone(), ResumeKind::None)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn viewed_survives_disconnect_and_restart() {
        let dir = temp_dir("viewed");
        let hub = hub_in(&dir);
        start(&hub).await;
        let a = open_session(&hub, &dir).await;
        let b = open_session(&hub, &dir).await;
        let (first, second) = (frontend(&hub), frontend(&hub));
        attach_front(&hub, &first, &a.id).await;
        attach_front(&hub, &second, &b.id).await;

        // Observers and control clients do not count.
        let observer = hub.add_conn();
        observer.lock().readonly = true;
        attach_front(&hub, &observer, &a.id).await;
        let control = hub.add_conn();
        attach_front(&hub, &control, &a.id).await;
        hub.remove_conn(first.id);
        hub.remove_conn(second.id);

        let hub = restart(&hub, &dir).await;
        assert_eq!(offer_of(&hub).unwrap().viewed, Some(b.id.clone()));

        b.lock().info.closed_at = Some(now_ms());
        save(&hub, &b);
        let hub = restart(&hub, &dir).await;
        assert_eq!(offer_of(&hub).unwrap().viewed, None);
        assert_eq!(offered(&hub), vec![(a.id.clone(), false)]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
