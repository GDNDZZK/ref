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
    let Ok(_edit) = hub.update.session_edit() else {
        return;
    };
    if hub.shutdown.is_cancelled() || !hub.update.last_open_allowed() {
        return;
    }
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
    if hub.shutdown.is_cancelled() || !hub.update.last_open_allowed() {
        return;
    }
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
        return Err(ApiError::from(
            "Stopped sessions cannot be restored until the update handoff is verified.",
        ));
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
    use crate::attachments::state_dir;
    use crate::hub::Conn;
    use crate::ops::CreateOpts;
    use crate::session::{PendingPerm, Session, new_message, user_message};
    use crate::update::resume::{UpdateResume, restore_after_update, write_resume};
    use ref_config::Config;
    use ref_proto::{
        Message, MessageSource, Part, PermissionRequest, Request, Role, ServerFrame, SessionStatus,
        ToolState, UpdatePhase, now_ms,
    };
    use sha2::{Digest, Sha256};
    use std::time::{Duration, Instant};

    fn private_dir(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        #[cfg(not(unix))]
        std::fs::create_dir(path).unwrap();
    }

    fn temp_dir(name: &str) -> PathBuf {
        let name = format!("ref-last-open-{name}-{}", crate::util::random_hex(6));
        let dir = crate::attachments::tests::fixture_temp().join(name);
        private_dir(&dir);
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
        let closed = open_session(&hub, &dir).await;
        assert!(Arc::ptr_eq(&hub.session(&closed.id).unwrap(), &closed));
        let closed_at = Some(now_ms());
        {
            let mut st = closed.lock();
            assert!(!st.closed && !st.text_base.conflicted());
            st.info.closed_at = closed_at;
        }
        save(&hub, &closed);
        assert!(stored_info(&hub, &closed.id).closed_at == closed_at);
        remove_original(&hub, &closed);
        assert!(stored_info(&hub, &closed.id).closed_at == closed_at);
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
        close_hub(hub);
        std::fs::remove_dir_all(dir).unwrap();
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
        let (busy, call) = stored_running(&hub, &dir).await;
        let call_message_id = call.id;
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
            assert_eq!(
                st.messages
                    .iter()
                    .filter(|m| m.id == call_message_id)
                    .count(),
                1
            );
            let call = &st.messages[st.find_message(&call_message_id).unwrap()];
            assert_eq!(call.parts.len(), 1);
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
        close_hub(hub);
        std::fs::remove_dir_all(dir).unwrap();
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

    fn update_dir(name: &str) -> PathBuf {
        let dir = temp_dir(name);
        state_dir(&dir).unwrap().verify().unwrap();
        for name in ["data", "state"] {
            let path = dir.join(name);
            private_dir(&path);
            state_dir(&path).unwrap().verify().unwrap();
        }
        dir
    }

    fn portable_hub(dir: &Path) -> Arc<Hub> {
        #[cfg(windows)]
        {
            use ref_win_install::{Scope, classify};
            let exe = std::env::current_exe().unwrap();
            let target = crate::update::install::windows_target();
            assert!(matches!(
                classify(exe.parent().unwrap(), target),
                Scope::Portable
            ));
        }
        let hub = hub_in(dir);
        assert!(!hub.opts.is_mock && hub.opts.home.is_none());
        assert_ready(&hub, None);
        hub
    }

    fn close_hub(hub: Arc<Hub>) {
        hub.last_open.release();
        hub.store.close().unwrap();
        drop(hub);
    }

    fn stored_info(hub: &Hub, sid: &str) -> SessionInfo {
        let mut infos = hub.store.infos(vec![sid.to_owned()]).unwrap();
        assert_eq!(infos.len(), 1);
        let info = infos.pop().unwrap();
        assert!(info.id == sid);
        info
    }

    fn history(hub: &Hub, sid: &str) -> Vec<Message> {
        hub.store.flush().unwrap();
        let saved = hub.store.load(sid).unwrap();
        assert!(saved.info.id == sid && saved.window_start_seq == 0);
        saved.messages
    }

    fn assert_same<T: Serialize + ?Sized>(actual: &T, expected: &T) {
        assert!(serde_json::to_value(actual).unwrap() == serde_json::to_value(expected).unwrap());
    }

    fn assert_running(hub: &Hub, sid: &str, expected: &Message) {
        let messages = history(hub, sid);
        let [prompt, call] = messages.as_slice() else {
            panic!("expected prompt and tool")
        };
        assert!(prompt.role == Role::User && prompt.source == MessageSource::Human);
        assert!(matches!(prompt.parts.as_slice(), [Part::Text { .. }]));
        assert!(prompt.raw_text() == "hello" && prompt.id != expected.id);
        assert_same(call, expected);
        let row = hub.store.load_message(sid, &expected.id).unwrap().unwrap();
        assert!(row.id == expected.id && row.role == Role::Assistant && row.time_end.is_none());
        assert!(matches!(row.parts.as_slice(), [Part::Tool {
            call_id, name, state: ToolState::Running, time_end: None, ..
        }] if call_id == "call_1" && name == "bash"));
        assert_same(&row, expected);
        assert!(stored_info(hub, sid).closed_at.is_none());
    }

    fn remove_original(hub: &Hub, s: &Arc<Session>) {
        let removed = hub.remove_session(&s.id).unwrap();
        assert!(Arc::ptr_eq(&removed, s));
        assert!(hub.session(&s.id).is_none());
    }

    // persist checks the registered pointer. A save after removal would silently do nothing.
    async fn stored_running(hub: &Arc<Hub>, dir: &Path) -> (Arc<Session>, Message) {
        let s = open_session(hub, dir).await;
        assert!(Arc::ptr_eq(&hub.session(&s.id).unwrap(), &s));
        let call = new_message(Role::Assistant, MessageSource::Human, vec![running_tool()]);
        let original = {
            let mut st = s.lock();
            assert!(!st.closed && !st.text_base.conflicted());
            st.messages.push(call.clone());
            st.messages.clone()
        };
        save(hub, &s);
        assert_running(hub, &s.id, &call);
        assert_same(&history(hub, &s.id), &original);
        remove_original(hub, &s);
        assert_running(hub, &s.id, &call);
        assert_same(&history(hub, &s.id), &original);
        (s, call)
    }

    const RESUME: &str = "update-resume.json";
    const RESULT: &str = "update-result.json";
    const PENDING: &str = "update-resume.pending";
    const CLAIMED: &str = "update-resume.claimed";
    const MAX_FIXTURE: u64 = 1 << 20;
    type FileId = (u64, u64);
    type SlotImage = [Option<(FileId, Vec<u8>)>; 4];

    fn slot_image(state: &Path) -> SlotImage {
        let dir = state_dir(state).unwrap();
        [RESUME, RESULT, PENDING, CLAIMED].map(|name| {
            dir.slot_file(name)
                .unwrap()
                .map(|file| (file.test_id(), file.read(MAX_FIXTURE).unwrap()))
        })
    }

    fn assert_slot(state: &Path, parent: FileId, expected: &SlotImage) {
        assert!(state_dir(state).unwrap().id() == parent);
        assert!(&slot_image(state) == expected);
    }

    fn empty_slot(state: &Path) -> FileId {
        let parent = state_dir(state).unwrap().id();
        assert_slot(state, parent, &Default::default());
        parent
    }

    fn handoff(sid: &str, kind: ResumeKind) -> UpdateResume {
        UpdateResume {
            created_at_ms: now_ms(),
            updated_from: "0.2.6".into(),
            updated_to: ref_proto::APP_VERSION.into(),
            sessions: vec![SuspendedSession {
                id: sid.into(),
                queue: vec![],
                kind,
            }],
            pending_update_tool: None,
        }
    }

    fn assert_resume(bytes: &[u8], expected: &UpdateResume) {
        assert!(bytes == serde_json::to_vec(expected).unwrap().as_slice());
        let a: UpdateResume = serde_json::from_slice(bytes).unwrap();
        assert!((0..=resume::RESUME_TTL_MS).contains(&(now_ms() - a.created_at_ms)));
        assert!(a.updated_from == "0.2.6" && a.updated_to == ref_proto::APP_VERSION);
        assert!(a.pending_update_tool.is_none());
        let [entry] = a.sessions.as_slice() else {
            panic!("expected one session")
        };
        assert!(entry.id == expected.sessions[0].id && entry.kind == expected.sessions[0].kind);
        assert!(entry.queue.is_empty());
    }

    fn grant(state: &Path, a: &UpdateResume) -> FileId {
        let parent = empty_slot(state);
        write_resume(state, a).unwrap();
        assert!(state_dir(state).unwrap().id() == parent);
        let [Some((id, bytes)), None, None, None] = slot_image(state) else {
            panic!("expected only a granted resume");
        };
        assert_resume(&bytes, a);
        id
    }

    #[derive(Clone, Copy)]
    enum BlockCase {
        Missed,
        PendingOnly,
        PendingPair,
        Claimed,
        BadResume,
        BadPending,
        BadClaimed,
    }

    fn seed_block(state: &Path, case: BlockCase, a: &UpdateResume) {
        use BlockCase::*;

        let bytes = serde_json::to_vec(a).unwrap();
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        // write_resume takes the lock itself. For X, rename that exact granted file.
        let original = match case {
            Missed => {
                grant(state, a);
                return;
            }
            Claimed => Some(grant(state, a)),
            _ => None,
        };
        let dir = state_dir(state).unwrap();
        let held = dir.slot_lock(None).unwrap();
        if let Some(id) = original {
            let granted = [Some((id, bytes.clone())), None, None, None];
            assert_slot(state, dir.id(), &granted);
            let file = dir.slot_file(RESUME).unwrap().unwrap();
            assert!(file.test_id() == id);
            let check = || {
                held.verify()?;
                for name in [RESULT, PENDING, CLAIMED] {
                    assert!(dir.slot_file(name)?.is_none());
                }
                Ok(())
            };
            let x = file
                .claim_seen(CLAIMED, MAX_FIXTURE, &digest, check, || {})
                .unwrap();
            assert!(x.test_id() == id);
            assert_slot(state, dir.id(), &[None, None, None, Some((id, bytes))]);
            return;
        }

        assert_slot(state, dir.id(), &Default::default());
        let mut expected: [Option<&[u8]>; 4] = [None; 4];
        match case {
            PendingOnly | PendingPair => {
                dir.publish(PENDING, &digest, || held.verify()).unwrap();
                expected[2] = Some(&digest);
                if matches!(case, PendingPair) {
                    dir.publish(RESUME, &bytes, || held.verify()).unwrap();
                    expected[0] = Some(&bytes);
                }
            }
            BadResume | BadPending | BadClaimed => {
                // P and X block by presence, not by decoding their contents.
                let (index, name) = match case {
                    BadResume => (0, RESUME),
                    BadPending => (2, PENDING),
                    _ => (3, CLAIMED),
                };
                dir.publish(name, b"invalid", || held.verify()).unwrap();
                expected[index] = Some(b"invalid");
            }
            Missed | Claimed => unreachable!(),
        }
        let image = slot_image(state);
        assert!(
            image
                .each_ref()
                .map(|f| f.as_ref().map(|(_, b)| b.as_slice()))
                == expected
        );
        if let [Some((_, raw)), None, Some((_, pending)), None] = &image {
            assert_resume(raw, a);
            assert!(pending.as_slice() == &Sha256::digest(raw)[..]);
        }
    }

    fn reprompt() -> ResumeKind {
        ResumeKind::Reprompt {
            wait_kind: "question".into(),
            detail: "confirm".into(),
        }
    }

    fn expected_file(entries: &[(&str, ResumeKind)]) -> LastOpenFile {
        LastOpenFile {
            sessions: entries
                .iter()
                .map(|(id, kind)| OpenSession {
                    id: id.to_string(),
                    kind: kind.clone(),
                })
                .collect(),
            viewed: None,
        }
    }

    fn assert_file(dir: &Path, expected: &LastOpenFile) -> Vec<u8> {
        let bytes = std::fs::read(file_path(dir)).unwrap();
        assert!(&serde_json::from_slice::<LastOpenFile>(&bytes).unwrap() == expected);
        bytes
    }

    fn old_file(dir: &Path, entries: &[(&str, ResumeKind)]) -> (LastOpenFile, Vec<u8>) {
        leave_file(dir, entries);
        let expected = expected_file(entries);
        let bytes = assert_file(dir, &expected);
        (expected, bytes)
    }

    fn assert_untracked(hub: &Hub, dir: &Path) {
        assert!(lock(&hub.last_open.tracker).is_none());
        assert!(offer_of(hub).is_none());
        let lock_path = dir.join("state").join(LOCK_FILE);
        assert!(
            matches!(lock_path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
        );
    }

    fn before_restore(hub: &Hub, dir: &Path) -> Arc<Conn> {
        assert_ready(hub, None);
        assert!(hub.sessions().is_empty());
        assert_untracked(hub, dir);
        let conn = frontend(hub);
        {
            let st = conn.lock();
            assert!(st.frontend && st.hello && !st.readonly && st.receives_broadcasts());
        }
        assert!(restore_frames(&conn).is_empty());
        conn
    }

    fn interrupted(hub: &Hub, sid: &str) -> RestoreOffer {
        let info = stored_info(hub, sid);
        assert!(info.closed_at.is_none());
        RestoreOffer {
            sessions: vec![RestoreCandidate {
                info,
                interrupted: true,
            }],
            viewed: None,
        }
    }

    fn assert_offer_frame(conn: &Conn, expected: &RestoreOffer) {
        let mut count = 0;
        for frame in conn.out.drain() {
            if let ServerFrame::RestoreOffer {
                offer,
                restored_ids,
            } = frame
            {
                assert!(offer.as_ref() == Some(expected) && restored_ids.is_empty());
                count += 1;
            }
        }
        assert_eq!(count, 1);
    }

    // These fixtures offer either nothing or exactly the first entry, ahead of any live one.
    fn assert_tracker(hub: &Hub, dir: &Path, file: &LastOpenFile, offer: Option<&RestoreOffer>) {
        {
            let guard = lock(&hub.last_open.tracker);
            let tracker = guard.as_ref().expect("tracker was not installed");
            assert!(!tracker.restoring && !tracker.frozen);
            assert!(tracker.viewed == file.viewed && tracker.written.as_ref() == Some(file));
            if let Some(expected) = offer {
                assert_eq!(tracker.offer.len(), 1);
                assert!(tracker.offer[0].entry == file.sessions[0]);
                assert!(tracker.offer[0].info == expected.sessions[0].info);
            } else {
                assert!(tracker.offer.is_empty());
            }
        }
        assert!(offer_of(hub).as_ref() == offer);
        assert_file(dir, file);
    }

    fn assert_ready(hub: &Hub, from: Option<&str>) {
        let status = hub.update.status_for(true);
        assert!(!hub.shutdown.is_cancelled() && hub.update.last_open_allowed());
        assert!(!hub.update.is_busy() && status.phase == UpdatePhase::Idle);
        assert!(status.error.is_none() && status.just_updated_from.as_deref() == from);
    }

    fn assert_blocked(hub: &Hub, missed: bool) {
        const ERROR: &str =
            "Cannot verify the update handoff. Inspect update state before retrying.";
        assert!(!hub.shutdown.is_cancelled() && !hub.update.last_open_allowed());
        let status = hub.update.status_for(true);
        assert!(status.phase == UpdatePhase::Error && status.error.as_deref() == Some(ERROR));
        assert!(status.just_updated_from.is_none());
        assert_eq!(hub.update.is_busy(), missed);
        if missed {
            assert!(
                !status.can_apply_update && status.cannot_apply_reason.as_deref() == Some(ERROR)
            );
        }
        drop(hub.update.session_edit().unwrap());
    }

    fn assert_refused(reply: Result<Value, ApiError>) {
        let Err(err) = reply else {
            panic!("answer unexpectedly succeeded")
        };
        assert!(err.code.is_none());
        assert!(
            err.message
                == "Stopped sessions cannot be restored until the update handoff is verified."
        );
    }

    async fn blocked_copy(case: BlockCase, old_kind: ResumeKind, kind: ResumeKind, reopen: bool) {
        let dir = update_dir("blocked-update");
        let hub = portable_hub(&dir);
        let (s, call) = stored_running(&hub, &dir).await;
        let original = history(&hub, &s.id);
        let (_, old) = old_file(&dir, &[(&s.id, old_kind)]);
        let state = dir.join("state");
        let parent = empty_slot(&state);
        seed_block(&state, case, &handoff(&s.id, kind));
        let image = slot_image(&state);
        let hub = if reopen {
            assert!(matches!(case, BlockCase::Claimed));
            close_hub(hub);
            portable_hub(&dir)
        } else {
            hub
        };
        let conn = before_restore(&hub, &dir);
        let unchanged = || {
            assert_untracked(&hub, &dir);
            assert!(restore_frames(&conn).is_empty());
            assert!(hub.sessions().is_empty());
            assert!(std::fs::read(file_path(&dir)).unwrap() == old);
            assert_slot(&state, parent, &image);
            assert_running(&hub, &s.id, &call);
            assert_same(&history(&hub, &s.id), &original);
        };
        unchanged();

        let missed = matches!(case, BlockCase::Missed);
        let edit = missed.then(|| hub.update.session_edit().unwrap());
        restore_after_update(&hub).await;
        drop(edit);
        assert_blocked(&hub, missed);
        unchanged();
        start(&hub).await;
        assert_blocked(&hub, missed);
        unchanged();
        for accept in [true, false] {
            assert_refused(
                crate::api::handle(&hub, &conn, Request::AnswerRestore { accept }).await,
            );
            assert_blocked(&hub, missed);
            unchanged();
        }
        close_hub(hub);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn failed_update_never_offers_stopped_copy() {
        use BlockCase::*;

        for old in [ResumeKind::Continue, reprompt()] {
            for case in [
                Missed,
                PendingOnly,
                PendingPair,
                Claimed,
                BadResume,
                BadPending,
                BadClaimed,
            ] {
                blocked_copy(case, old.clone(), ResumeKind::Continue, false).await;
            }
            blocked_copy(Claimed, old, ResumeKind::Continue, true).await;
        }
        // Same idle handoff as the granted control below, but P is still present.
        blocked_copy(PendingPair, ResumeKind::Continue, ResumeKind::None, false).await;
    }

    #[tokio::test]
    async fn missed_restore_does_not_consume_an_existing_offer() {
        let dir = update_dir("existing-offer");
        let hub = portable_hub(&dir);
        let (s, call) = stored_running(&hub, &dir).await;
        let original = history(&hub, &s.id);
        let (file, old) = old_file(&dir, &[(&s.id, ResumeKind::Continue)]);
        let offer = interrupted(&hub, &s.id);
        let state = dir.join("state");
        let parent = empty_slot(&state);
        let conn = before_restore(&hub, &dir);
        restore_after_update(&hub).await;
        assert_ready(&hub, None);
        assert_untracked(&hub, &dir);
        assert!(hub.sessions().is_empty());
        assert_slot(&state, parent, &Default::default());
        assert!(restore_frames(&conn).is_empty());
        start(&hub).await;
        assert_offer_frame(&conn, &offer);
        let unchanged = || {
            assert_tracker(&hub, &dir, &file, Some(&offer));
            assert!(restore_frames(&conn).is_empty() && hub.sessions().is_empty());
            assert!(std::fs::read(file_path(&dir)).unwrap() == old);
            assert_slot(&state, parent, &Default::default());
            assert_running(&hub, &s.id, &call);
            assert_same(&history(&hub, &s.id), &original);
        };
        unchanged();

        let edit = hub.update.session_edit().unwrap();
        restore_after_update(&hub).await;
        drop(edit);
        assert_blocked(&hub, true);
        unchanged();
        for accept in [true, false] {
            let edit = hub.update.session_edit().unwrap();
            assert_refused(answer(&hub, accept).await);
            drop(edit);
            assert_blocked(&hub, true);
            unchanged();
            assert_refused(
                crate::api::handle(&hub, &conn, Request::AnswerRestore { accept }).await,
            );
            assert_blocked(&hub, true);
            unchanged();
        }
        close_hub(hub);
        std::fs::remove_dir_all(dir).unwrap();
    }

    async fn start_after_handoff(
        hub: &Arc<Hub>,
        dir: &Path,
        old: &Arc<Session>,
        running: Option<&Message>,
    ) -> Arc<Conn> {
        let state = dir.join("state");
        let parent = empty_slot(&state);
        let original = history(hub, &old.id);
        assert!(stored_info(hub, &old.id).closed_at.is_none());
        assert_eq!(original.len(), if running.is_some() { 2 } else { 1 });
        assert!(original[0].role == Role::User && original[0].raw_text() == "hello");
        if let Some(call) = running {
            assert_running(hub, &old.id, call);
        }
        grant(&state, &handoff(&old.id, ResumeKind::None));
        let conn = before_restore(hub, dir);

        restore_after_update(hub).await;
        assert_ready(hub, Some("0.2.6"));
        assert_slot(&state, parent, &Default::default());
        assert_untracked(hub, dir);
        assert!(restore_frames(&conn).is_empty());
        assert_eq!(hub.sessions().len(), 1);
        let live = hub.session(&old.id).unwrap();
        assert!(live.id == old.id && !Arc::ptr_eq(&live, old));
        {
            let st = live.lock();
            assert!(!st.closed && st.info.live && st.info.status == SessionStatus::Idle);
            assert!(st.run.is_none() && st.queue.is_empty() && st.handoff_queue.is_none());
            if let Some(call) = running {
                // Ordinary load cancels unfinished bash tools, not an update-tool settlement.
                assert_eq!(st.messages.len(), 2);
                assert_same(&st.messages[0], &original[0]);
                assert!(st.messages[1].id == call.id);
                assert!(matches!(
                    st.messages[1].parts.as_slice(),
                    [Part::Tool {
                        state: ToolState::Cancelled,
                        ..
                    }]
                ));
            } else {
                assert_same(&st.messages, &original);
            }
        }

        start(hub).await;
        assert!(Arc::ptr_eq(&hub.session(&old.id).unwrap(), &live));
        assert_ready(hub, Some("0.2.6"));
        assert_slot(&state, parent, &Default::default());
        conn
    }

    #[tokio::test]
    async fn update_restore_then_offer_has_no_duplicates() {
        for running in [false, true] {
            let dir = update_dir("update");
            let hub = portable_hub(&dir);
            let (s, kind, call) = if running {
                // Granted counterpart to PendingPair with an idle handoff.
                let (s, call) = stored_running(&hub, &dir).await;
                (s, ResumeKind::Continue, Some(call))
            } else {
                (stored_session(&hub, &dir).await, ResumeKind::None, None)
            };
            old_file(&dir, &[(&s.id, kind)]);
            let conn = start_after_handoff(&hub, &dir, &s, call.as_ref()).await;
            let mut file = expected_file(&[(&s.id, ResumeKind::None)]);
            assert_tracker(&hub, &dir, &file, None);
            assert!(offer_of(&hub).is_none() && restore_frames(&conn).is_empty());
            assert!(written(&dir) == vec![(s.id.clone(), ResumeKind::None)]);

            // An unchanged file alone would also pass if start were a no-op.
            let before = assert_file(&dir, &file);
            hub.last_open.note_viewed(&s.id);
            hub.last_open.observe(&hub);
            file.viewed = Some(s.id.clone());
            assert_tracker(&hub, &dir, &file, None);
            assert!(assert_file(&dir, &file) != before);
            assert!(restore_frames(&conn).is_empty());
            close_hub(hub);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn update_restore_offers_only_unrelated_history() {
        let dir = update_dir("unrelated");
        let hub = portable_hub(&dir);
        let s = stored_session(&hub, &dir).await;
        let u = stored_session(&hub, &dir).await;
        old_file(&dir, &[(&s.id, ResumeKind::Continue), (&u.id, reprompt())]);
        let offer = interrupted(&hub, &u.id);
        let conn = start_after_handoff(&hub, &dir, &s, None).await;
        let file = expected_file(&[(&u.id, reprompt()), (&s.id, ResumeKind::None)]);
        assert_tracker(&hub, &dir, &file, Some(&offer));
        assert_offer_frame(&conn, &offer);
        assert!(hub.session(&u.id).is_none());
        close_hub(hub);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn stopped_copy_is_offered_without_update() {
        for kind in [ResumeKind::Continue, reprompt()] {
            for inspect_empty in [false, true] {
                let dir = update_dir("no-update");
                let hub = portable_hub(&dir);
                let (s, call) = stored_running(&hub, &dir).await;
                let original = history(&hub, &s.id);
                let (file, _) = old_file(&dir, &[(&s.id, kind.clone())]);
                let offer = interrupted(&hub, &s.id);
                let state = dir.join("state");
                let parent = empty_slot(&state);
                let conn = before_restore(&hub, &dir);
                if inspect_empty {
                    restore_after_update(&hub).await;
                }
                assert_ready(&hub, None);
                assert_untracked(&hub, &dir);
                assert!(hub.sessions().is_empty());
                assert_slot(&state, parent, &Default::default());
                assert!(restore_frames(&conn).is_empty());
                start(&hub).await;
                assert_tracker(&hub, &dir, &file, Some(&offer));
                assert_offer_frame(&conn, &offer);
                assert!(hub.sessions().is_empty());
                assert_slot(&state, parent, &Default::default());
                assert_running(&hub, &s.id, &call);
                assert_same(&history(&hub, &s.id), &original);

                let request = Request::AnswerRestore { accept: false };
                let reply = crate::api::handle(&hub, &conn, request).await.unwrap();
                assert!(reply == json!({ "restored_ids": [], "failed": [] }));
                assert!(restore_frames(&conn) == vec![(false, Vec::<String>::new())]);
                assert_tracker(&hub, &dir, &LastOpenFile::default(), None);
                assert!(hub.sessions().is_empty());
                assert_slot(&state, parent, &Default::default());
                assert_running(&hub, &s.id, &call);
                assert_same(&history(&hub, &s.id), &original);
                close_hub(hub);
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn viewed_survives_disconnect_and_restart() {
        let dir = temp_dir("viewed");
        let h0 = hub_in(&dir);
        start(&h0).await;
        let viewed = || {
            let guard = lock(&h0.last_open.tracker);
            guard.as_ref().expect("initial tracker").viewed.clone()
        };
        assert!(viewed().is_none(), "initial view");
        let a = open_session(&h0, &dir).await;
        let b = open_session(&h0, &dir).await;
        let (aid, bid) = (a.id.clone(), b.id.clone());
        assert!(aid != bid, "distinct sessions");
        for s in [&a, &b] {
            assert!(
                h0.session(&s.id).is_some_and(|live| Arc::ptr_eq(&live, s)),
                "initial live"
            );
        }
        let original = b.lock().messages.clone();
        let [prompt] = original.as_slice() else {
            panic!("initial prompt count")
        };
        assert!(
            prompt.role == Role::User && prompt.source == MessageSource::Human,
            "initial prompt"
        );
        let check_rows = |hub: &Hub, closed_at: Option<i64>, stage: &str| {
            let rows = hub
                .store
                .infos(vec![aid.clone(), bid.clone()])
                .unwrap_or_else(|_| panic!("{stage}: read history"));
            assert!(rows.len() == 2, "{stage}: history count");
            assert!(
                rows.iter().any(|i| i.id == aid && i.closed_at.is_none()),
                "{stage}: first row"
            );
            assert!(
                rows.iter().any(|i| i.id == bid && i.closed_at == closed_at),
                "{stage}: second row"
            );
        };
        check_rows(&h0, None, "initial");

        let (first, second) = (frontend(&h0), frontend(&h0));
        assert!(first.id != second.id, "distinct frontends");
        for conn in [&first, &second] {
            let st = conn.lock();
            assert!(st.hello && st.frontend && !st.readonly, "frontend role");
        }
        attach_front(&h0, &first, &aid).await;
        assert!(viewed().as_ref() == Some(&aid), "first attach");
        attach_front(&h0, &second, &bid).await;
        assert!(viewed().as_ref() == Some(&bid), "second attach");

        // Observers and control clients do not count.
        let observer = h0.add_conn();
        observer.lock().readonly = true;
        attach_front(&h0, &observer, &aid).await;
        {
            let st = observer.lock();
            assert!(st.readonly && !st.frontend, "observer role");
            assert!(
                st.watch.contains(&aid) && !st.fg.contains(&aid),
                "observer watch"
            );
        }
        assert!(viewed().as_ref() == Some(&bid), "observer attach");
        let control = h0.add_conn();
        attach_front(&h0, &control, &aid).await;
        {
            let st = control.lock();
            assert!(
                !st.readonly && !st.frontend && st.fg.contains(&aid),
                "control foreground"
            );
        }
        assert!(viewed().as_ref() == Some(&bid), "control attach");
        h0.remove_conn(first.id);
        assert!(viewed().as_ref() == Some(&bid), "first disconnect");
        h0.remove_conn(second.id);
        assert!(viewed().as_ref() == Some(&bid), "second disconnect");
        for conn in [&first, &second] {
            assert!(conn.kill.is_cancelled(), "frontend cancelled");
            assert!(
                !h0.conns().iter().any(|c| c.id == conn.id),
                "frontend removed"
            );
        }

        let h1 = restart(&h0, &dir).await;
        assert!(lock(&h0.last_open.tracker).is_none(), "initial release");
        assert!(
            h0.session(&bid).is_some_and(|live| Arc::ptr_eq(&live, &b)),
            "old live session"
        );
        assert!(h1.sessions().is_empty(), "first restart live table");
        check_rows(&h1, None, "first restart");
        let offer = offer_of(&h1).expect("first restart offer");
        assert!(offer.viewed.as_ref() == Some(&bid), "first restart view");

        // Compare both offers with the real file order, not the session creation order.
        let read_bytes = |stage: &str| {
            std::fs::read(file_path(&dir)).unwrap_or_else(|_| panic!("{stage}: read file"))
        };
        let check_snapshot = |hub: &Hub, offer: &RestoreOffer, bytes: &[u8], stage: &str| {
            let file = serde_json::from_slice::<LastOpenFile>(bytes)
                .unwrap_or_else(|_| panic!("{stage}: decode file"));
            assert!(file.viewed == offer.viewed, "{stage}: file view");
            assert!(
                file.sessions.len() == offer.sessions.len(),
                "{stage}: offer count"
            );
            for (entry, candidate) in file.sessions.iter().zip(&offer.sessions) {
                assert!(entry.id == candidate.info.id, "{stage}: offer order");
                assert!(
                    entry.kind == ResumeKind::None && !candidate.interrupted,
                    "{stage}: idle"
                );
            }
            let guard = lock(&hub.last_open.tracker);
            let tracker = guard.as_ref().unwrap_or_else(|| panic!("{stage}: tracker"));
            assert!(
                !tracker.frozen && !tracker.restoring,
                "{stage}: tracker state"
            );
            assert!(tracker.viewed == file.viewed, "{stage}: tracker view");
            assert!(
                tracker.written.as_ref() == Some(&file),
                "{stage}: written file"
            );
            assert!(
                tracker.offer.len() == file.sessions.len(),
                "{stage}: tracked count"
            );
            for (item, entry) in tracker.offer.iter().zip(&file.sessions) {
                assert!(
                    item.entry == *entry && item.info.id == entry.id,
                    "{stage}: tracked offer"
                );
            }
        };
        let before = read_bytes("first restart");
        assert!(offer.sessions.len() == 2, "first restart count");
        for id in [&aid, &bid] {
            assert!(
                offer.sessions.iter().any(|c| &c.info.id == id),
                "first restart candidate"
            );
        }
        check_snapshot(&h1, &offer, &before, "first restart");
        assert!(h0.store.close().is_ok(), "initial store close");
        drop((first, second, observer, control, a, h0));

        // Loading on h1 would dismiss the entire offer. Close on the next hub before it
        // starts tracking so install must filter the original file against the updated DB.
        crate::ops::shutdown_all(&h1).await;
        assert!(
            lock(&h1.last_open.tracker).is_none(),
            "first restart release"
        );
        assert!(
            read_bytes("first shutdown") == before,
            "unanswered offer changed"
        );
        assert!(h1.store.close().is_ok(), "first restart store close");
        drop(h1);
        let h2 = hub_in(&dir);
        assert!(lock(&h2.last_open.tracker).is_none(), "tracker before load");
        assert!(h2.sessions().is_empty(), "live table before load");
        assert!(read_bytes("before load") == before, "file before load");
        check_rows(&h2, None, "before load");
        let b2 = {
            let edit = h2
                .update
                .session_edit()
                .unwrap_or_else(|_| panic!("close admission"));
            let b2 = crate::ops::get_or_load(&h2, &bid)
                .await
                .unwrap_or_else(|_| panic!("reload session"));
            assert!(b2.id == bid && !Arc::ptr_eq(&b2, &b), "reloaded identity");
            assert!(
                h2.session(&bid).is_some_and(|live| Arc::ptr_eq(&live, &b2)),
                "reloaded live"
            );
            assert!(h2.session(&aid).is_none(), "unrelated session loaded");
            {
                let st = b2.lock();
                assert!(!st.closed && st.info.closed_at.is_none(), "reloaded open");
                assert!(
                    !st.text_base.conflicted() && st.run.is_none(),
                    "reloaded idle"
                );
            }
            assert!(
                crate::ops::close_in_edit(&h2, &b2, &edit).await.is_ok(),
                "checked close"
            );
            b2
        };
        let closed_at = {
            let st = b2.lock();
            assert!(st.closed, "closed state");
            st.info.closed_at.expect("close timestamp")
        };
        assert!(h2.store.flush().is_ok(), "close flush");
        check_rows(&h2, Some(closed_at), "after close");
        let saved = h2
            .store
            .load(&bid)
            .unwrap_or_else(|_| panic!("load closed history"));
        assert!(
            saved.info.id == bid && saved.info.closed_at == Some(closed_at),
            "closed history"
        );
        assert_same(&saved.messages, &original);
        assert!(h2.sessions().is_empty(), "live table after close");
        assert!(lock(&h2.last_open.tracker).is_none(), "tracker after close");
        assert!(read_bytes("after close") == before, "close changed file");
        drop((b, b2));

        start(&h2).await;
        let final_offer = offer_of(&h2).expect("second restart offer");
        assert!(final_offer.viewed.is_none(), "second restart view");
        assert!(
            offered(&h2) == [(aid.clone(), false)],
            "second restart candidates"
        );
        let after = read_bytes("second restart");
        assert!(after != before, "stale file after second restart");
        check_snapshot(&h2, &final_offer, &after, "second restart");
        assert!(h2.sessions().is_empty(), "second restart live table");
        check_rows(&h2, Some(closed_at), "second restart");
        crate::ops::shutdown_all(&h2).await;
        assert!(
            lock(&h2.last_open.tracker).is_none(),
            "second restart release"
        );
        assert!(h2.store.close().is_ok(), "second restart store close");
        drop(h2);
        assert!(
            std::fs::remove_dir_all(dir).is_ok(),
            "remove test directory"
        );
    }
}
