//! Silent graceful session suspend/resume and post-update error handoff files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ref_proto::{Message, MessageSource, SessionStatus, ToolState};
use serde::{Deserialize, Serialize};

use crate::hub::Hub;
use crate::session::{Session, SessionState, user_message};
use crate::util::write_atomic;

/// TTL for `update-resume.json` and `update-result.json` (10 minutes).
pub const RESUME_TTL_MS: i64 = 10 * 60 * 1000;
/// Allowed future clock skew when validating file timestamps (1 minute).
const MAX_FUTURE_SKEW_MS: i64 = 60 * 1000;

const RESUME_FILE: &str = "update-resume.json";
const RESULT_FILE: &str = "update-result.json";

const UPDATE_CONTINUE_REMINDER: &str = "[Reminder] This session was paused for a ref update restart and has been restored. Check the current state and continue your work from where you left off.";
const STOPPED_TOOLS_NOTE: &str = "Tool calls that were still running are marked cancelled and were not run again; they may have partly or fully run.";

/// Why a restored session was interrupted; picks the reminder it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartCause {
    Update,
    Stopped,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResumeKind {
    #[default]
    None,
    Continue,
    Reprompt {
        wait_kind: String,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingUpdateTool {
    pub session_id: String,
    pub message_id: String,
    pub call_id: String,
    pub part_index: usize,
    pub from_version: String,
    pub to_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuspendedSession {
    pub id: String,
    #[serde(default)]
    pub queue: Vec<Message>,
    #[serde(default)]
    pub kind: ResumeKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResume {
    pub created_at_ms: i64,
    pub updated_from: String,
    pub updated_to: String,
    #[serde(default)]
    pub sessions: Vec<SuspendedSession>,
    #[serde(default)]
    pub pending_update_tool: Option<PendingUpdateTool>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResultFile {
    pub created_at_ms: i64,
    pub from_version: String,
    pub to_version: String,
    pub error: String,
}

pub fn resume_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RESUME_FILE)
}

pub fn result_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RESULT_FILE)
}

#[cfg(windows)]
pub(super) fn handoff_dir(
    state: &Path,
    install: ref_win_install::Id,
    tx: ref_win_install::Id,
) -> anyhow::Result<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let mut dir = state.to_owned();
    for component in ["updates".to_owned(), install.to_string(), tx.to_string()] {
        dir.push(component);
        match std::fs::symlink_metadata(&dir) {
            Ok(m) => anyhow::ensure!(
                m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "unsafe update handoff directory {}", dir.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(dir)
}

#[cfg(windows)]
fn managed_success(outcome: &ref_win_install::Outcome, running: &str, target: &str) -> bool {
    outcome.decision == ref_win_install::Decision::Committed
        && outcome.to_version == target
        && should_mark_just_updated(false, running, target)
}

#[cfg(windows)]
fn attempt(
    hub: &Hub,
    state: &Path,
) -> anyhow::Result<Option<(PathBuf, Option<(ref_win_install::Outcome, std::fs::File)>)>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let Some(owner) = hub.update.checked_scope().map_err(anyhow::Error::msg)? else {
        return Ok(Some((state.to_owned(), None)));
    };
    let Some(last) = ref_win_install::txn::last(&owner)? else {
        return Ok(None);
    };
    let dir = handoff_dir(state, owner.install_id, last.tx_id)?;
    // Serialize consumption of both files if two servers start concurrently.
    // No persistent mutex, and no fall-through to another attempt on failure.
    let claim = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&dir);
    match claim {
        Ok(file) => Ok(Some((dir, Some((last, file))))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn infer_resume_kind(st: &SessionState) -> ResumeKind {
    match &st.info.status {
        SessionStatus::Idle => ResumeKind::None,
        SessionStatus::Busy
        | SessionStatus::Running
        | SessionStatus::Retrying { .. }
        | SessionStatus::Compacting => ResumeKind::Continue,
        SessionStatus::WaitingPermission => {
            let tools: Vec<&str> = st.perms.iter().map(|p| p.request.tool.as_str()).collect();
            let detail = if tools.is_empty() {
                "permission".to_string()
            } else {
                tools.join(", ")
            };
            ResumeKind::Reprompt {
                wait_kind: "permission".into(),
                detail,
            }
        }
        SessionStatus::WaitingQuestion => {
            let headers: Vec<&str> = st
                .questions
                .iter()
                .flat_map(|q| q.request.questions.iter().map(|qq| qq.header.as_str()))
                .collect();
            let detail = if headers.is_empty() {
                "question".to_string()
            } else {
                headers.join(", ")
            };
            ResumeKind::Reprompt {
                wait_kind: "question".into(),
                detail,
            }
        }
    }
}

/// Captures all live sessions, their resume kinds, and pending queues, clearing in-memory queues
/// and marking every live session for persistence so `ops::shutdown_all` saves them cleanly
/// without duplicating queued messages or restarting runs during shutdown.
pub fn suspend_live_sessions(
    hub: &Hub,
    state_dir: &Path,
    from_version: &str,
    to_version: &str,
    pending_tool: Option<PendingUpdateTool>,
) -> anyhow::Result<UpdateResume> {
    let mut sessions = Vec::new();
    for s in hub.sessions() {
        let mut st = s.lock();
        if st.closed {
            continue;
        }
        st.force_persist = true;
        let is_pending_tool_session = pending_tool
            .as_ref()
            .is_some_and(|pt| pt.session_id == s.id);
        let kind = if is_pending_tool_session {
            ResumeKind::None
        } else {
            infer_resume_kind(&st)
        };
        let queue: Vec<Message> = st.queue.drain(..).collect();
        sessions.push(SuspendedSession {
            id: s.id.clone(),
            queue,
            kind,
        });
    }
    let resume = UpdateResume {
        created_at_ms: ref_proto::now_ms(),
        updated_from: from_version.to_string(),
        updated_to: to_version.to_string(),
        sessions,
        pending_update_tool: pending_tool,
    };
    if let Err(e) = write_resume(state_dir, &resume) {
        restore_suspended_queues(hub, resume.sessions);
        return Err(e);
    }
    Ok(resume)
}

/// Restores previously drained queues back to the front of each live session's queue.
pub(crate) fn restore_suspended_queues(hub: &Hub, sessions: Vec<SuspendedSession>) {
    for entry in sessions {
        if !entry.queue.is_empty()
            && let Some(s) = hub.session(&entry.id)
        {
            let mut st = s.lock();
            for msg in entry.queue.into_iter().rev() {
                st.queue.push_front(msg);
            }
        }
    }
}

pub fn write_resume(state_dir: &Path, resume: &UpdateResume) -> anyhow::Result<()> {
    let data = serde_json::to_vec_pretty(resume)?;
    write_atomic(&resume_path(state_dir), &data, true)?;
    Ok(())
}

pub fn write_result(state_dir: &Path, result: &UpdateResultFile) -> anyhow::Result<()> {
    let data = serde_json::to_vec_pretty(result)?;
    write_atomic(&result_path(state_dir), &data, true)?;
    Ok(())
}

fn is_fresh(created_at_ms: i64, now_ms: i64) -> bool {
    if created_at_ms > now_ms.saturating_add(MAX_FUTURE_SKEW_MS) {
        return false;
    }
    now_ms.saturating_sub(created_at_ms) <= RESUME_TTL_MS
}

/// Reads and unconditionally removes `update-resume.json`; returns `Some` only if fresh.
pub fn consume_resume(state_dir: &Path) -> Option<UpdateResume> {
    consume_resume_at(state_dir, ref_proto::now_ms())
}

pub(crate) fn consume_resume_at(state_dir: &Path, now_ms: i64) -> Option<UpdateResume> {
    let path = resume_path(state_dir);
    let raw = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", path.display());
            let _ = std::fs::remove_file(&path);
            return None;
        }
    };
    let _ = std::fs::remove_file(&path);
    match serde_json::from_slice::<UpdateResume>(&raw) {
        Ok(r) if is_fresh(r.created_at_ms, now_ms) => Some(r),
        Ok(_) => {
            tracing::info!("ignoring expired {}", path.display());
            None
        }
        Err(e) => {
            tracing::warn!("ignoring corrupt {}: {e}", path.display());
            None
        }
    }
}

/// Reads and unconditionally removes `update-result.json`; returns `Some` only if fresh.
pub fn consume_result(state_dir: &Path) -> Option<UpdateResultFile> {
    consume_result_at(state_dir, ref_proto::now_ms())
}

pub(crate) fn consume_result_at(state_dir: &Path, now_ms: i64) -> Option<UpdateResultFile> {
    let path = result_path(state_dir);
    let raw = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", path.display());
            let _ = std::fs::remove_file(&path);
            return None;
        }
    };
    let _ = std::fs::remove_file(&path);
    match serde_json::from_slice::<UpdateResultFile>(&raw) {
        Ok(r) if is_fresh(r.created_at_ms, now_ms) => Some(r),
        Ok(_) => {
            tracing::info!("ignoring expired {}", path.display());
            None
        }
        Err(e) => {
            tracing::warn!("ignoring corrupt {}: {e}", path.display());
            None
        }
    }
}

/// Returns `true` only when no post-update error occurred and the running version matches the
/// intended update target after stripping any leading `v`/`V`.
fn should_mark_just_updated(had_error: bool, current_version: &str, expected_target: &str) -> bool {
    if had_error {
        return false;
    }
    let current = crate::update::semver::normalize_version(current_version);
    let target = crate::update::semver::normalize_version(expected_target);
    !current.is_empty() && current == target
}

fn settle_pending_update_tool(
    pt: &PendingUpdateTool,
    update_succeeded: bool,
    error_text: Option<&str>,
) -> (ToolState, ref_tools::ToolOutput) {
    if update_succeeded {
        return (
            ToolState::Done,
            ref_tools::ToolOutput::ok(format!(
                "Updated successfully from {} to {}.",
                pt.from_version,
                ref_proto::APP_VERSION
            )),
        );
    }
    let text = match error_text {
        Some(err) => format!(
            "Update from {} to {} failed: {err}",
            pt.from_version, pt.to_version
        ),
        None => format!(
            "Update from {} to {} did not complete; still running {}.",
            pt.from_version,
            pt.to_version,
            ref_proto::APP_VERSION
        ),
    };
    (ToolState::Error, ref_tools::ToolOutput::err(text))
}

/// Loads a suspended session and queues the messages that were drained from it, returning it with
/// the kind of resumption it needs.
pub(crate) async fn load_suspended(
    hub: &Arc<Hub>,
    entry: SuspendedSession,
) -> Result<(Arc<Session>, ResumeKind), String> {
    let session = crate::ops::get_or_load(hub, &entry.id).await?;
    let mut restored_queue = false;
    if !entry.queue.is_empty() {
        let mut st = session.lock();
        let existing_ids: HashSet<String> = st
            .messages
            .iter()
            .chain(st.queue.iter())
            .map(|m| m.id.clone())
            .collect();
        for msg in entry.queue {
            if !existing_ids.contains(&msg.id) {
                st.queue.push_back(msg);
                restored_queue = true;
            }
        }
        if restored_queue {
            st.force_persist = true;
            crate::engine::emit_queue(hub, &session, &st);
        }
    }
    if restored_queue {
        crate::ops::persist(hub, &session);
    }
    Ok((session, entry.kind))
}

/// Sends the reminder `kind` calls for, which starts a turn. A session that needs none only runs
/// when it has queued messages.
pub(crate) fn resume_by_kind(
    hub: &Arc<Hub>,
    session: &Arc<Session>,
    kind: ResumeKind,
    cause: RestartCause,
) {
    let text = match kind {
        ResumeKind::None => {
            if !session.lock().queue.is_empty() {
                crate::engine::resume_run(hub, session);
            }
            return;
        }
        ResumeKind::Continue => match cause {
            RestartCause::Update => UPDATE_CONTINUE_REMINDER.to_string(),
            RestartCause::Stopped => format!(
                "[Reminder] ref-server stopped while this session was working, and the session has been restored. {STOPPED_TOOLS_NOTE} Check the current state before you continue from where you left off."
            ),
        },
        ResumeKind::Reprompt { wait_kind, detail } => match cause {
            RestartCause::Update => format!(
                "[Reminder] This session was paused for a ref update restart while waiting for user input ({wait_kind}: {detail}). Re-issue the pending {wait_kind} request for confirmation without skipping it."
            ),
            RestartCause::Stopped => format!(
                "[Reminder] ref-server stopped while this session was waiting for user input ({wait_kind}: {detail}), and the session has been restored. {STOPPED_TOOLS_NOTE} Check the current state before you continue from where you left off. Re-issue the pending {wait_kind} request for confirmation without skipping it."
            ),
        },
    };
    let msg = user_message(MessageSource::Reminder, text, vec![]);
    crate::engine::submit(hub, session, msg);
}

/// Called right after `ref_server::start` (non-mock): consumes `update-result.json` and
/// `update-resume.json`, restores live sessions + pending queues, settles any deferred update
/// tool call, and resumes interrupted sessions.
pub async fn restore_after_update(hub: &Arc<Hub>) {
    let Some(state_dir) = hub.opts.state_dir.as_deref() else {
        return;
    };
    #[cfg(windows)]
    let (dir, managed) = match attempt(hub, state_dir) {
        Ok(Some(attempt)) => attempt,
        Ok(None) => return,
        Err(e) => {
            hub.update.set_post_update_error(format!("Cannot verify update handoff: {e:#}"));
            return;
        }
    };
    #[cfg(windows)]
    let state_dir = dir.as_path();
    let update_err = consume_result(state_dir);
    let error_text = update_err.as_ref().map(|r| r.error.clone());
    let had_error = if let Some(res) = update_err {
        tracing::warn!(
            from = %res.from_version,
            to = %res.to_version,
            "previous update reported an error: {}",
            res.error
        );
        hub.update.set_post_update_error(res.error);
        true
    } else {
        false
    };

    let Some(resume) = consume_resume(state_dir) else {
        return;
    };

    let update_succeeded =
        should_mark_just_updated(had_error, ref_proto::APP_VERSION, &resume.updated_to);
    let pending_tool = resume.pending_update_tool.as_ref();
    #[cfg(windows)]
    let update_succeeded = match managed {
        Some((outcome, _claim)) => {
            let success = update_succeeded
                && outcome.from_version == resume.updated_from
                && managed_success(&outcome, ref_proto::APP_VERSION, &resume.updated_to)
                && pending_tool.is_none_or(|pt| {
                    pt.from_version == resume.updated_from && pt.to_version == resume.updated_to
                });
            if !success && !had_error {
                hub.update.set_post_update_error(format!(
                    "Update {} did not complete as requested ({:?})", outcome.tx_id, outcome.decision
                ));
            }
            success
        }
        None => update_succeeded,
    };

    let mut restored = 0usize;
    for entry in resume.sessions {
        let id = entry.id.clone();
        let (session, kind) = match load_suspended(hub, entry).await {
            Ok(loaded) => loaded,
            Err(e) => {
                tracing::warn!(session = %id, "cannot restore suspended session: {e}");
                continue;
            }
        };
        match pending_tool.filter(|pt| pt.session_id == id) {
            Some(pt) => {
                #[cfg(windows)]
                if matches!(&hub.update.scope, Ok(Some(_))) {
                    let st = session.lock();
                    let part = st.find_message(&pt.message_id)
                        .and_then(|index| st.messages[index].parts.get(pt.part_index));
                    if !matches!(part, Some(ref_proto::Part::Tool { call_id, name, .. })
                        if call_id == &pt.call_id && name == "ref_update")
                    {
                        tracing::warn!(session = %id, "ignoring mismatched deferred update tool");
                        drop(st);
                        resume_by_kind(hub, &session, kind, RestartCause::Update);
                        continue;
                    }
                }
                let (state, out) =
                    settle_pending_update_tool(pt, update_succeeded, error_text.as_deref());
                // `ops::get_or_load` marks unfinished tools as `Cancelled` on load; `finish_tool` overwrites it to final `Done`/`Error`.
                crate::engine::finish_tool(
                    hub,
                    &session,
                    &pt.message_id,
                    pt.part_index,
                    state,
                    out,
                );
                crate::ops::persist(hub, &session);
                crate::engine::resume_run(hub, &session);
            }
            None => resume_by_kind(hub, &session, kind, RestartCause::Update),
        }
        restored += 1;
    }
    tracing::info!(
        restored,
        from = %resume.updated_from,
        to = %resume.updated_to,
        "restored live sessions after restart"
    );
    if update_succeeded {
        hub.update.set_just_updated_from(Some(resume.updated_from));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{PendingPerm, PendingQuestion};
    use ref_config::Config;
    use ref_proto::{
        Part, PermissionRequest, Question, QuestionRequest, Role, SessionInfo, UpdatePhase,
    };
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ref-update-resume-{name}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_session(
        id: &str,
        cwd: &str,
        status: SessionStatus,
        messages: Vec<Message>,
    ) -> Arc<Session> {
        Session::new(
            SessionInfo {
                id: id.into(),
                name: id.into(),
                title: String::new(),
                agent: "ref".into(),
                model: ref_proto::ModelRef::default(),
                cwd: cwd.into(),
                created_at: 0,
                updated_at: 0,
                status,
                attached: 0,
                live: true,
                parent: None,
                must_report: false,
                context: Default::default(),
                todos: Vec::new(),
                busy_since: None,
                last_error: None,
                pinned_at: None,
                closed_at: None,
                goal: None,
            },
            messages,
            Arc::new(Config::default()),
            false,
            false,
        )
    }

    #[test]
    fn resume_round_trip_is_one_shot_and_enforces_ttl() {
        let dir = temp_dir("roundtrip");
        let now = 1_760_000_000_000i64;
        let msg = Message {
            id: "msg_1".into(),
            role: Role::User,
            time: now,
            time_end: None,
            source: MessageSource::Human,
            parts: vec![Part::Text {
                text: "queued prompt".into(),
                time: now,
            }],
            model: None,
            agent: None,
            usage: None,
            error: None,
            goal_context: None,
        };
        let resume = UpdateResume {
            created_at_ms: now,
            updated_from: "0.2.6".into(),
            updated_to: "0.2.7".into(),
            sessions: vec![SuspendedSession {
                id: "ses_abc".into(),
                queue: vec![msg],
                kind: ResumeKind::Continue,
            }],
            pending_update_tool: None,
        };
        write_resume(&dir, &resume).unwrap();
        assert!(resume_path(&dir).exists());

        // Consuming once returns the payload and deletes the file.
        let loaded = consume_resume_at(&dir, now + 5_000).unwrap();
        assert_eq!(loaded.updated_from, "0.2.6");
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].queue.len(), 1);
        assert_eq!(loaded.sessions[0].kind, ResumeKind::Continue);
        assert!(!resume_path(&dir).exists());
        assert!(consume_resume_at(&dir, now + 5_000).is_none());

        // Expired resume file is deleted and ignored.
        write_resume(&dir, &resume).unwrap();
        assert!(consume_resume_at(&dir, now + RESUME_TTL_MS + 1).is_none());
        assert!(!resume_path(&dir).exists());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resume_kind_and_pending_tool_serde_and_legacy_compat() {
        let pt = PendingUpdateTool {
            session_id: "ses_upd".into(),
            message_id: "msg_upd".into(),
            call_id: "call_1".into(),
            part_index: 2,
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
        };
        let resume = UpdateResume {
            created_at_ms: 1_760_000_000_000,
            updated_from: "0.2.6".into(),
            updated_to: "0.2.7".into(),
            sessions: vec![
                SuspendedSession {
                    id: "ses_none".into(),
                    queue: vec![],
                    kind: ResumeKind::None,
                },
                SuspendedSession {
                    id: "ses_cont".into(),
                    queue: vec![],
                    kind: ResumeKind::Continue,
                },
                SuspendedSession {
                    id: "ses_rep".into(),
                    queue: vec![],
                    kind: ResumeKind::Reprompt {
                        wait_kind: "permission".into(),
                        detail: "bash".into(),
                    },
                },
            ],
            pending_update_tool: Some(pt.clone()),
        };
        let raw = serde_json::to_string(&resume).unwrap();
        let decoded: UpdateResume = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded.sessions[0].kind, ResumeKind::None);
        assert_eq!(decoded.sessions[1].kind, ResumeKind::Continue);
        assert_eq!(
            decoded.sessions[2].kind,
            ResumeKind::Reprompt {
                wait_kind: "permission".into(),
                detail: "bash".into(),
            }
        );
        assert_eq!(decoded.pending_update_tool, Some(pt));

        // Legacy JSON without `kind` or `pending_update_tool` deserializes with defaults.
        let legacy = r#"{
            "created_at_ms": 1760000000000,
            "updated_from": "0.2.5",
            "updated_to": "0.2.6",
            "sessions": [{ "id": "ses_legacy", "queue": [] }]
        }"#;
        let parsed: UpdateResume = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.sessions.len(), 1);
        assert_eq!(parsed.sessions[0].kind, ResumeKind::None);
        assert_eq!(parsed.pending_update_tool, None);
    }

    #[tokio::test]
    async fn suspend_live_sessions_infers_kinds_and_deduplicates_pending_tool() {
        let dir = temp_dir("suspend-kinds");
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(state_dir.clone());
        let hub = Hub::new(opts);

        let cwd = dir.to_string_lossy().to_string();
        let s_idle = test_session("ses_idle", &cwd, SessionStatus::Idle, vec![]);
        let s_busy = test_session("ses_busy", &cwd, SessionStatus::Busy, vec![]);
        let s_perm = test_session("ses_perm", &cwd, SessionStatus::WaitingPermission, vec![]);
        s_perm.lock().perms.push(PendingPerm {
            request: PermissionRequest {
                session_id: "ses_perm".into(),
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
        let s_q = test_session("ses_q", &cwd, SessionStatus::WaitingQuestion, vec![]);
        s_q.lock().questions.push(PendingQuestion {
            request: QuestionRequest {
                session_id: "ses_q".into(),
                message_id: "msg_q".into(),
                call_id: "call_q".into(),
                questions: vec![Question {
                    question: "Which target?".into(),
                    header: "Target".into(),
                    options: vec![],
                    multiple: false,
                    custom: true,
                }],
                time: 0,
            },
            tx: None,
        });
        let s_updater = test_session("ses_updater", &cwd, SessionStatus::Running, vec![]);

        for s in [&s_idle, &s_busy, &s_perm, &s_q, &s_updater] {
            hub.insert_session(s.clone());
        }

        let pt = PendingUpdateTool {
            session_id: "ses_updater".into(),
            message_id: "msg_u".into(),
            call_id: "call_u".into(),
            part_index: 0,
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
        };
        let suspended =
            suspend_live_sessions(&hub, &state_dir, "0.2.6", "0.2.7", Some(pt.clone())).unwrap();
        assert_eq!(suspended.pending_update_tool, Some(pt));

        let kind_of = |id: &str| {
            suspended
                .sessions
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.kind.clone())
                .unwrap()
        };
        assert_eq!(kind_of("ses_idle"), ResumeKind::None);
        assert_eq!(kind_of("ses_busy"), ResumeKind::Continue);
        assert_eq!(
            kind_of("ses_perm"),
            ResumeKind::Reprompt {
                wait_kind: "permission".into(),
                detail: "bash".into(),
            }
        );
        assert_eq!(
            kind_of("ses_q"),
            ResumeKind::Reprompt {
                wait_kind: "question".into(),
                detail: "Target".into(),
            }
        );
        // The session owning `pending_update_tool` is forced to `ResumeKind::None`.
        assert_eq!(kind_of("ses_updater"), ResumeKind::None);

        crate::ops::shutdown_all(&hub).await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn restore_after_update_settles_pending_tool_success_and_failure() {
        async fn run_case(
            name: &str,
            updated_to: &str,
            result_error: Option<&str>,
        ) -> (ToolState, String, UpdatePhase, Option<String>) {
            let dir = temp_dir(name);
            let data_dir = dir.join("data");
            let state_dir = dir.join("state");
            std::fs::create_dir_all(&state_dir).unwrap();
            let cwd = dir.to_string_lossy().to_string();

            // Persist a session with an in-flight `ref_update(action="apply")` tool call.
            {
                let mut opts = crate::HubOptions::new(data_dir.clone());
                opts.home = None;
                opts.state_dir = Some(state_dir.clone());
                let hub = Hub::new(opts);
                let msg = Message {
                    id: "msg_upd".into(),
                    role: Role::Assistant,
                    time: 100,
                    time_end: Some(100),
                    source: MessageSource::Human,
                    parts: vec![Part::Tool {
                        call_id: "call_upd".into(),
                        name: "ref_update".into(),
                        purpose: "apply update".into(),
                        input: json!({"action": "apply"}),
                        raw_input: r#"{"action":"apply"}"#.into(),
                        state: ToolState::Running,
                        output: None,
                        meta: None,
                        images: vec![],
                        time: 100,
                        time_end: None,
                        run_at: None,
                        provider_data: None,
                    }],
                    model: None,
                    agent: Some("ref".into()),
                    usage: None,
                    error: None,
                    goal_context: None,
                };
                let s = test_session("ses_upd", &cwd, SessionStatus::Running, vec![msg]);
                s.lock().force_persist = true;
                hub.store.save(s.persisted());
                hub.store.flush().unwrap();
            }

            let now = ref_proto::now_ms();
            let pt = PendingUpdateTool {
                session_id: "ses_upd".into(),
                message_id: "msg_upd".into(),
                call_id: "call_upd".into(),
                part_index: 0,
                from_version: "0.2.6".into(),
                to_version: updated_to.into(),
            };
            let resume = UpdateResume {
                created_at_ms: now,
                updated_from: "0.2.6".into(),
                updated_to: updated_to.into(),
                sessions: vec![SuspendedSession {
                    id: "ses_upd".into(),
                    queue: vec![],
                    kind: ResumeKind::None,
                }],
                pending_update_tool: Some(pt),
            };
            write_resume(&state_dir, &resume).unwrap();
            if let Some(err) = result_error {
                write_result(
                    &state_dir,
                    &UpdateResultFile {
                        created_at_ms: now,
                        from_version: "0.2.6".into(),
                        to_version: updated_to.into(),
                        error: err.into(),
                    },
                )
                .unwrap();
            }

            let mut opts = crate::HubOptions::new(data_dir);
            opts.home = None;
            opts.state_dir = Some(state_dir);
            let hub = Hub::new(opts);
            restore_after_update(&hub).await;

            let s = hub.session("ses_upd").expect("session restored");
            let (tool_state, tool_output) = {
                let st = s.lock();
                let mi = st.find_message("msg_upd").expect("assistant msg present");
                match &st.messages[mi].parts[0] {
                    Part::Tool { state, output, .. } => {
                        (*state, output.clone().unwrap_or_default())
                    }
                    other => panic!("unexpected part: {other:?}"),
                }
            };
            let upd_status = hub.update.status_for(true);
            crate::ops::shutdown_all(&hub).await;
            drop(s);
            drop(hub);
            let _ = std::fs::remove_dir_all(dir);
            (
                tool_state,
                tool_output,
                upd_status.phase,
                upd_status.just_updated_from,
            )
        }

        // 1. Success: running version matches updated_to without error.
        let (st_ok, out_ok, _phase_ok, just_ok) =
            run_case("settle-ok", ref_proto::APP_VERSION, None).await;
        assert_eq!(st_ok, ToolState::Done);
        assert_eq!(
            out_ok,
            format!(
                "Updated successfully from 0.2.6 to {}.",
                ref_proto::APP_VERSION
            )
        );
        assert_eq!(just_ok.as_deref(), Some("0.2.6"));

        // 2. Failure with update-result.json error file.
        let (st_err, out_err, phase_err, just_err) =
            run_case("settle-err", "0.2.7", Some("file locked")).await;
        assert_eq!(st_err, ToolState::Error);
        assert_eq!(out_err, "Update from 0.2.6 to 0.2.7 failed: file locked");
        assert_eq!(phase_err, UpdatePhase::Error);
        assert_eq!(just_err, None);

        // 3. Failure without error file (version mismatch / aborted before swap).
        let (st_mis, out_mis, _phase_mis, just_mis) =
            run_case("settle-mismatch", "99.99.99", None).await;
        assert_eq!(st_mis, ToolState::Error);
        assert_eq!(
            out_mis,
            format!(
                "Update from 0.2.6 to 99.99.99 did not complete; still running {}.",
                ref_proto::APP_VERSION
            )
        );
        assert_eq!(just_mis, None);
    }

    #[tokio::test]
    async fn resume_by_kind_text_depends_on_cause() {
        let dir = temp_dir("cause");
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        let hub = Hub::new(opts);
        let cwd = dir.to_string_lossy().to_string();

        let reprompt = ResumeKind::Reprompt {
            wait_kind: "permission".into(),
            detail: "bash".into(),
        };
        let cases = [
            (
                ResumeKind::Continue,
                RestartCause::Update,
                "paused for a ref update restart and has been restored",
            ),
            (
                ResumeKind::Continue,
                RestartCause::Stopped,
                "ref-server stopped while this session was working",
            ),
            (
                reprompt.clone(),
                RestartCause::Update,
                "update restart while waiting for user input (permission: bash)",
            ),
            (
                reprompt,
                RestartCause::Stopped,
                "stopped while this session was waiting for user input (permission: bash)",
            ),
        ];
        for (i, (kind, cause, expected)) in cases.into_iter().enumerate() {
            let s = test_session(&format!("ses_{i}"), &cwd, SessionStatus::Idle, vec![]);
            hub.insert_session(s.clone());
            resume_by_kind(&hub, &s, kind, cause);

            let sent = s.lock().messages.last().map(Message::raw_text);
            let sent = sent.expect("a reminder was sent");
            assert!(sent.starts_with(crate::session::REMINDER_PREFIX), "{sent}");
            assert!(sent.contains(expected), "{sent}");
            if cause == RestartCause::Stopped {
                // Both stopped reminders warn about the cancelled tool calls.
                assert!(sent.contains(STOPPED_TOOLS_NOTE), "{sent}");
            }
        }

        let idle = test_session("ses_idle", &cwd, SessionStatus::Idle, vec![]);
        hub.insert_session(idle.clone());
        resume_by_kind(&hub, &idle, ResumeKind::None, RestartCause::Stopped);
        {
            let st = idle.lock();
            assert!(st.messages.is_empty());
            assert!(st.run.is_none());
        }

        crate::ops::shutdown_all(&hub).await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn result_file_round_trip_and_ttl() {
        let dir = temp_dir("result");
        let now = 1_760_000_000_000i64;
        let res = UpdateResultFile {
            created_at_ms: now,
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
            error: "file locked".into(),
        };
        write_result(&dir, &res).unwrap();
        let loaded = consume_result_at(&dir, now + 1000).unwrap();
        assert_eq!(loaded.error, "file locked");
        assert!(!result_path(&dir).exists());

        write_result(&dir, &res).unwrap();
        assert!(consume_result_at(&dir, now + RESUME_TTL_MS + 10).is_none());
        assert!(!result_path(&dir).exists());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn managed_success_requires_commit() {
        use ref_win_install::{Decision, Id, Outcome};

        let mut result = Outcome {
            tx_id: Id([3; 16]),
            decision: Decision::Committed,
            from_version: "2.0.0".into(),
            to_version: "1.0.0-rc.1".into(),
            failure: None,
        };
        let target = "1.0.0-rc.1";
        assert!(managed_success(&result, target, target));
        assert!(!managed_success(&result, "2.0.0", target));
        assert!(!managed_success(&result, "2.0.0", "2.0.0"));
        for decision in [Decision::Cancelled, Decision::RolledBack] {
            result.decision = decision;
            assert!(!managed_success(&result, target, target));
        }
    }

    #[cfg(windows)]
    #[test]
    fn managed_handoff_is_scoped_by_install_and_attempt() {
        use ref_win_install::Id;

        let dir = temp_dir("handoff");
        let a = Id([1; 16]);
        let b = Id([2; 16]);
        let here = handoff_dir(&dir, a, b).unwrap();
        let res = UpdateResume {
            created_at_ms: ref_proto::now_ms(),
            updated_from: "0.2.6".into(),
            updated_to: "0.2.7".into(),
            sessions: Vec::new(),
            pending_update_tool: None,
        };
        write_resume(&here, &res).unwrap();
        assert!(consume_resume(&dir).is_none());
        assert!(consume_resume(&handoff_dir(&dir, b, b).unwrap()).is_none());
        assert!(consume_resume(&handoff_dir(&dir, a, a).unwrap()).is_none());
        assert!(consume_resume(&here).is_some());
        assert!(consume_resume(&here).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_mark_just_updated_requires_matching_target_without_error() {
        // Upgrade match (with and without leading `v`/`V`).
        assert!(should_mark_just_updated(false, "0.2.7-rc.9", "0.2.7-rc.9"));
        assert!(should_mark_just_updated(false, "0.2.7-rc.9", "v0.2.7-rc.9"));
        assert!(should_mark_just_updated(false, "v0.2.7", "0.2.7"));
        assert!(should_mark_just_updated(false, "V0.2.7", "v0.2.7"));

        // Downgrade match (current version equals the older target version).
        assert!(should_mark_just_updated(false, "0.2.6", "v0.2.6"));
        assert!(should_mark_just_updated(false, "0.2.7-rc.7", "0.2.7-rc.7"));

        // Version unchanged / swap aborted before replacing binaries.
        assert!(!should_mark_just_updated(false, "0.2.7-rc.8", "0.2.7-rc.9"));
        assert!(!should_mark_just_updated(
            false,
            "0.2.7-rc.8",
            "v0.2.7-rc.9"
        ));

        // Post-update error suppresses `just_updated_from` even when versions match.
        assert!(!should_mark_just_updated(true, "0.2.7-rc.9", "0.2.7-rc.9"));
        assert!(!should_mark_just_updated(true, "0.2.7-rc.9", "v0.2.7-rc.9"));

        // Empty or prefix-only strings never match.
        assert!(!should_mark_just_updated(false, "", ""));
        assert!(!should_mark_just_updated(false, "   ", "   "));
        assert!(!should_mark_just_updated(false, "v", "v"));
        assert!(!should_mark_just_updated(false, "", "0.2.7-rc.9"));
        assert!(!should_mark_just_updated(false, "0.2.7-rc.9", ""));
    }
}
