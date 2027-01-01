//! Silent graceful session suspend/resume and post-update error handoff files.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Context, ensure};
use ref_proto::{Message, MessageSource, Part, Role, SessionStatus, ToolState};
#[cfg(windows)]
use ref_win_install::{Decision, Id, Identity, Outcome, txn};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::attachments;
use crate::hub::Hub;
use crate::session::{Session, SessionState, user_message};
use crate::util::write_atomic;

/// TTL for `update-resume.json` and `update-result.json` (10 minutes).
pub const RESUME_TTL_MS: i64 = 10 * 60 * 1000;
/// Allowed future clock skew when validating file timestamps (1 minute).
const MAX_FUTURE_SKEW_MS: i64 = 60 * 1000;
const MAX_RESUME: u64 = 128 << 20;

const RESUME_FILE: &str = "update-resume.json";
const RESULT_FILE: &str = "update-result.json";

#[cfg(windows)]
const FEEDBACK_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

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

#[derive(Deserialize)]
struct RawUpdateResume {
    created_at_ms: i64,
    updated_from: String,
    updated_to: String,
    #[serde(default)]
    sessions: Vec<Box<RawValue>>,
    #[serde(default)]
    pending_update_tool: Option<PendingUpdateTool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResultFile {
    pub created_at_ms: i64,
    pub from_version: String,
    pub to_version: String,
    pub error: String,
}

#[cfg(windows)]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManagedResume {
    pub install_id: Id,
    pub tx_id: Id,
    pub resume: UpdateResume,
}

#[cfg(windows)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManagedResume {
    install_id: Id,
    tx_id: Id,
    resume: RawUpdateResume,
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Restart {
    Started,
    Failed,
    NotAttempted,
}

#[cfg(windows)]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManagedResult {
    pub install_id: Id,
    pub tx_id: Id,
    pub from_version: String,
    pub to_version: String,
    pub created_at_ms: i64,
    pub decision: Option<Decision>,
    pub restart: Restart,
    pub receiver: Option<(u32, u64)>,
    pub error: Option<String>,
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
    ensure!(
        state.is_absolute()
            && !state
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "expected an absolute state directory"
    );
    Ok(state
        .join("updates")
        .join(install.to_string())
        .join(tx.to_string()))
}

fn read_bounded(path: &Path, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "update handoff file exceeds size limit",
        ));
    }
    Ok(Some(bytes))
}

fn claim_file(path: &Path) -> io::Result<Option<PathBuf>> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(RESUME_FILE);
    let claimed = path.with_file_name(format!(
        "{name}.claiming-{}-{}",
        std::process::id(),
        crate::util::random_hex(6)
    ));
    match std::fs::rename(path, &claimed) {
        Ok(()) => Ok(Some(claimed)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn claim_and_read(path: &Path, max_bytes: u64) -> io::Result<Option<(PathBuf, Vec<u8>)>> {
    let Some(claimed) = claim_file(path)? else {
        return Ok(None);
    };
    match read_bounded(&claimed, max_bytes) {
        Ok(Some(bytes)) => Ok(Some((claimed, bytes))),
        Ok(None) => Ok(None),
        Err(e) => {
            remove_or_warn(&claimed);
            Err(e)
        }
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() as u64 <= MAX_RESUME,
        "update handoff file exceeds size limit"
    );
    write_atomic(path, &bytes, true).with_context(|| format!("cannot write {}", path.display()))
}

fn remove_or_warn(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != ErrorKind::NotFound
    {
        tracing::warn!(
            path = %path.display(),
            error = %e,
            "failed to remove update handoff file"
        );
    }
}

fn archive_or_warn(path: &Path, tag: &str) {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("update-resume.json");
    let archived = path.with_file_name(format!("{name}.{tag}-{}", crate::util::random_hex(6)));
    match std::fs::rename(path, &archived) {
        Ok(()) => {
            tracing::warn!(
                from = %path.display(),
                to = %archived.display(),
                "archived update handoff file for inspection"
            );
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(
                from = %path.display(),
                to = %archived.display(),
                error = %e,
                "failed to archive update handoff file"
            );
        }
    }
}

pub fn write_resume(state_dir: &Path, resume: &UpdateResume) -> anyhow::Result<()> {
    write_json(&resume_path(state_dir), resume)
}

pub fn write_result(state_dir: &Path, result: &UpdateResultFile) -> anyhow::Result<()> {
    write_json(&result_path(state_dir), result)
}

#[cfg(windows)]
pub(super) fn write_managed_resume(dir: &Path, envelope: &ManagedResume) -> anyhow::Result<()> {
    write_json(&resume_path(dir), envelope)
}

#[cfg(windows)]
pub(super) fn write_managed_result(dir: &Path, result: &ManagedResult) -> anyhow::Result<()> {
    write_json(&result_path(dir), result)
}

fn is_fresh(created_at_ms: i64, now_ms: i64) -> bool {
    if created_at_ms > now_ms.saturating_add(MAX_FUTURE_SKEW_MS) {
        return false;
    }
    now_ms.saturating_sub(created_at_ms) <= RESUME_TTL_MS
}

fn versions_match(a: &str, b: &str) -> bool {
    let na = crate::update::semver::normalize_version(a);
    let nb = crate::update::semver::normalize_version(b);
    !na.is_empty() && na == nb
}

pub fn consume_resume(state_dir: &Path) -> Option<UpdateResume> {
    consume_resume_at(state_dir, ref_proto::now_ms())
}

pub(crate) fn consume_resume_at(state_dir: &Path, now_ms: i64) -> Option<UpdateResume> {
    let path = resume_path(state_dir);
    let (claimed, bytes) = match claim_and_read(&path, MAX_RESUME) {
        Ok(Some(v)) => v,
        Ok(None) => return None,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to read update resume file"
            );
            return None;
        }
    };
    let resume: UpdateResume = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                line = e.line(),
                column = e.column(),
                category = ?e.classify(),
                "ignoring malformed update resume file"
            );
            archive_or_warn(&claimed, "corrupt");
            return None;
        }
    };
    remove_or_warn(&claimed);
    if !is_fresh(resume.created_at_ms, now_ms) {
        tracing::warn!(
            path = %path.display(),
            "ignoring expired update resume file"
        );
        return None;
    }
    Some(resume)
}

pub fn consume_result(state_dir: &Path) -> Option<UpdateResultFile> {
    consume_result_at(state_dir, ref_proto::now_ms())
}

pub(crate) fn consume_result_at(state_dir: &Path, now_ms: i64) -> Option<UpdateResultFile> {
    let path = result_path(state_dir);
    let (claimed, bytes) = match claim_and_read(&path, MAX_RESUME) {
        Ok(Some(v)) => v,
        Ok(None) => return None,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to read update result file"
            );
            return None;
        }
    };
    let result: UpdateResultFile = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                line = e.line(),
                column = e.column(),
                category = ?e.classify(),
                "ignoring malformed update result file"
            );
            archive_or_warn(&claimed, "corrupt");
            return None;
        }
    };
    remove_or_warn(&claimed);
    if !is_fresh(result.created_at_ms, now_ms) {
        tracing::warn!(
            path = %path.display(),
            "ignoring expired update result file"
        );
        return None;
    }
    Some(result)
}

#[cfg(windows)]
fn managed_success(outcome: &Outcome, running: &str, target: &str) -> bool {
    outcome.decision == Decision::Committed
        && outcome.to_version == target
        && should_mark_just_updated(false, running, target)
}

#[cfg(windows)]
fn verify_managed_resume(
    data: &RawManagedResume,
    owner: &Identity,
    last: &Outcome,
    now_ms: i64,
) -> anyhow::Result<()> {
    ensure!(
        data.install_id == owner.install_id && data.tx_id == last.tx_id,
        "wrong resume transaction"
    );
    ensure!(
        is_fresh(data.resume.created_at_ms, now_ms),
        "expired update resume"
    );
    ensure!(
        data.resume.updated_from == last.from_version && data.resume.updated_to == last.to_version,
        "wrong resume versions"
    );
    Ok(())
}

#[cfg(windows)]
fn verify_result(
    result: &ManagedResult,
    owner: &Identity,
    last: &Outcome,
    now_ms: i64,
) -> anyhow::Result<bool> {
    ensure!(
        result.install_id == owner.install_id
            && result.tx_id == last.tx_id
            && result.from_version == last.from_version
            && result.to_version == last.to_version,
        "wrong restart transaction or versions"
    );
    ensure!(
        is_fresh(result.created_at_ms, now_ms),
        "expired restart feedback"
    );
    ensure!(
        result.decision == Some(last.decision),
        "unconfirmed installation decision"
    );
    ensure!(
        last.decision != Decision::Cancelled,
        "update cancelled; skipping automatic restore"
    );
    match result.restart {
        Restart::Started => {
            ensure!(result.receiver.is_some(), "missing restart receiver");
            ensure!(
                result.error.is_none() == (last.decision == Decision::Committed),
                "conflicting restart feedback"
            );
        }
        Restart::Failed => ensure!(result.error.is_some(), "missing restart error"),
        Restart::NotAttempted => {
            anyhow::bail!("restart not attempted")
        }
    }
    super::managed::is_receiver(&owner.app, result.receiver)
}

#[cfg(windows)]
fn restart_succeeded(last: &Outcome, result: &ManagedResult, running: &str, target: &str) -> bool {
    managed_success(last, running, target)
        && result.restart == Restart::Started
        && result
            .receiver
            .is_some_and(|(pid, _)| pid == std::process::id())
        && result.error.is_none()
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

struct Held {
    session: Arc<Session>,
    run: Option<u64>,
    queue: Arc<[Message]>,
}

pub(super) struct Suspension {
    hub: Arc<Hub>,
    _edit: tokio::sync::OwnedRwLockWriteGuard<()>,
    held: Vec<Held>,
    resume: Option<UpdateResume>,
    cleanup_path: Option<PathBuf>,
    settled: bool,
}

fn current(hub: &Hub, session: &Arc<Session>, st: &SessionState) -> bool {
    !st.closed
        && hub
            .session(&session.id)
            .is_some_and(|live| Arc::ptr_eq(&live, session))
}

impl Held {
    fn owns(&self, hub: &Hub, st: &SessionState) -> bool {
        current(hub, &self.session, st)
            && st
                .handoff_queue
                .as_ref()
                .is_some_and(|shadow| Arc::ptr_eq(shadow, &self.queue))
    }

    fn restore(&self, hub: &Arc<Hub>) -> anyhow::Result<()> {
        let s = &self.session;
        let mut st = s.lock();
        ensure!(self.owns(hub, &st), "session queue ownership changed");
        let mut restore = Vec::new();
        for msg in self.queue.iter() {
            let mut matches = st
                .messages
                .iter()
                .chain(&st.queue)
                .filter(|m| m.id == msg.id);
            if let Some(existing) = matches.next() {
                ensure!(
                    matches.next().is_none() && crate::session::same_handoff_message(existing, msg),
                    "conflicting message id while restoring session queue"
                );
            }
            if !st.messages.iter().any(|m| m.id == msg.id) {
                restore.push(msg.clone());
            }
        }
        let held_ids: HashSet<_> = self.queue.iter().map(|m| &m.id).collect();
        st.queue.retain(|m| !held_ids.contains(&m.id));
        for msg in restore.into_iter().rev() {
            st.queue.push_front(msg);
        }
        st.handoff_queue = None;
        let finished = self.run.filter(|id| {
            st.run.is_none()
                && st.last_run_id == Some(*id)
                && !st.queue.is_empty()
                && !hub.shutdown.is_cancelled()
                && !st.text_base.conflicted()
        });
        let human = st
            .queue
            .iter()
            .any(|m| matches!(m.source, MessageSource::Human | MessageSource::Spawn { .. }));
        if finished.is_some() && st.user_aborted && !human {
            while let Some(m) = st.queue.pop_front() {
                hub.emit_message(&s.id, &m);
                st.push_message(m);
            }
        }
        crate::engine::emit_queue(hub, s, &st);
        drop(st);
        crate::ops::persist(hub, s);
        if let Some(run) = finished {
            crate::engine::resume_restored_run(hub, s, run);
        }
        Ok(())
    }
}

impl Suspension {
    fn departing(&self) {
        self.hub.update.departing.store(true, Ordering::Release);
    }

    pub(super) fn rollback(mut self) -> anyhow::Result<()> {
        let mut errors = Vec::new();
        for held in &self.held {
            if let Err(e) = held.restore(&self.hub) {
                tracing::error!(
                    session_id = %held.session.id,
                    error = %e,
                    "failed to restore suspended session queue"
                );
                errors.push(format!("{}: {e}", held.session.id));
            }
        }
        if let Some(path) = self.cleanup_path.take()
            && let Err(e) = std::fs::remove_file(&path)
            && e.kind() != ErrorKind::NotFound
        {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to remove unpublished update resume file during rollback"
            );
            errors.push(format!("remove {}: {e}", path.display()));
        }
        self.settled = true;
        ensure!(
            errors.is_empty(),
            "handoff rollback incomplete: {}",
            errors.join("; ")
        );
        Ok(())
    }

    pub(super) fn commit(mut self) -> UpdateResume {
        self.departing();
        self.settled = true;
        self.cleanup_path = None;
        for held in &self.held {
            let mut st = held.session.lock();
            if held.owns(&self.hub, &st) {
                st.handoff_queue = None;
            } else {
                tracing::warn!(
                    session_id = %held.session.id,
                    "session changed after update grant; retaining handoff shadow"
                );
            }
        }
        self.resume.take().expect("unsettled handoff")
    }

    #[cfg(windows)]
    pub(super) fn uncertain(mut self) {
        self.departing();
        self.settled = true;
        self.cleanup_path = None;
    }
}

impl Drop for Suspension {
    fn drop(&mut self) {
        if !self.settled {
            self.departing();
            tracing::error!("update handoff unresolved; retained queues and departure guard");
        }
    }
}

fn pending_matches(st: &SessionState, tool: &PendingUpdateTool, restoring: bool) -> bool {
    let Some(index) = st.find_message(&tool.message_id) else {
        return false;
    };
    if !st.writable_from().is_some_and(|start| index >= start) {
        return false;
    }
    let message = &st.messages[index];
    message.role == Role::Assistant
        && matches!(
            message.parts.get(tool.part_index),
            Some(Part::Tool {
                call_id,
                name,
                state,
                ..
            }) if call_id == &tool.call_id
                && name == "ref_update"
                && (*state == ToolState::Running
                    || (restoring && *state == ToolState::Cancelled))
        )
}

pub(super) fn suspend_for_apply(
    hub: &Arc<Hub>,
    state_dir: &Path,
    from_version: &str,
    to_version: &str,
    pending_tool: Option<PendingUpdateTool>,
) -> anyhow::Result<Suspension> {
    let mut suspension = suspend_with(hub, from_version, to_version, pending_tool, |resume| {
        write_resume(state_dir, resume)
    })?;
    suspension.cleanup_path = Some(resume_path(state_dir));
    Ok(suspension)
}

pub(super) fn suspend_with(
    hub: &Arc<Hub>,
    from_version: &str,
    to_version: &str,
    pending_tool: Option<PendingUpdateTool>,
    publish: impl FnOnce(&UpdateResume) -> anyhow::Result<()>,
) -> anyhow::Result<Suspension> {
    let edit = hub.update.begin_handoff().map_err(anyhow::Error::msg)?;
    ensure!(
        !hub.shutdown.is_cancelled(),
        "server shutdown interrupted session handoff"
    );
    let suspension = Suspension {
        hub: hub.clone(),
        _edit: edit,
        held: Vec::new(),
        resume: None,
        cleanup_path: None,
        settled: false,
    };
    capture_with(
        suspension,
        from_version,
        to_version,
        pending_tool,
        |_, resume| publish(resume),
    )
}

fn capture_with(
    mut suspension: Suspension,
    from_version: &str,
    to_version: &str,
    pending_tool: Option<PendingUpdateTool>,
    publish: impl FnOnce(&mut Suspension, &UpdateResume) -> anyhow::Result<()>,
) -> anyhow::Result<Suspension> {
    let hub = &suspension.hub.clone();
    let capture = (|| -> anyhow::Result<UpdateResume> {
        let mut sessions = Vec::new();
        let mut captured_tool = None;
        for s in hub.sessions() {
            let mut st = s.lock();
            if st.closed {
                continue;
            }
            ensure!(
                current(hub, &s, &st) && st.handoff_queue.is_none() && !st.text_base.conflicted(),
                "session {} is not eligible for update handoff",
                s.id
            );
            let kind = if let Some(tool) = pending_tool.as_ref().filter(|pt| pt.session_id == s.id)
            {
                ensure!(
                    pending_matches(&st, tool, false)
                        && tool.from_version == from_version
                        && tool.to_version == to_version,
                    "pending update tool does not match session {}",
                    s.id
                );
                captured_tool = Some(tool.clone());
                ResumeKind::None
            } else {
                infer_resume_kind(&st)
            };
            let mut ids = HashSet::new();
            ensure!(
                st.queue.iter().all(|m| ids.insert(&m.id)),
                "duplicate queued message id in session {}",
                s.id
            );
            ensure!(
                st.messages.iter().all(|m| !ids.contains(&m.id)),
                "queued message id collides with history in session {}",
                s.id
            );
            drop(ids);
            let queue: Arc<[Message]> = st.queue.drain(..).collect::<Vec<_>>().into();
            st.handoff_queue = Some(queue.clone());
            st.force_persist = true;
            suspension.held.push(Held {
                session: s.clone(),
                run: st.run.as_ref().map(|run| run.id),
                queue: queue.clone(),
            });
            drop(st);
            sessions.push(SuspendedSession {
                id: s.id.clone(),
                queue: queue.to_vec(),
                kind,
            });
        }
        let resume = UpdateResume {
            created_at_ms: ref_proto::now_ms(),
            updated_from: from_version.to_owned(),
            updated_to: to_version.to_owned(),
            sessions,
            pending_update_tool: captured_tool,
        };
        for held in &suspension.held {
            let st = held.session.lock();
            ensure!(
                held.owns(hub, &st) && !st.text_base.conflicted(),
                "session {} changed during update handoff",
                held.session.id
            );
        }
        ensure!(
            !hub.shutdown.is_cancelled(),
            "server shutdown interrupted session handoff"
        );
        publish(&mut suspension, &resume)?;
        Ok(resume)
    })();
    match capture {
        Ok(resume) => {
            suspension.resume = Some(resume);
            Ok(suspension)
        }
        Err(err) => {
            super::fail_pending_update_tool(hub, "Session handoff failed.");
            if let Err(rb) = suspension.rollback() {
                return Err(err.context(format!("handoff rollback also failed: {rb:#}")));
            }
            Err(err)
        }
    }
}

/// Returns `true` only when no post-update error occurred and the running version matches the
/// intended update target after stripping any leading `v`/`V`.
fn should_mark_just_updated(had_error: bool, current_version: &str, expected_target: &str) -> bool {
    if had_error {
        return false;
    }
    versions_match(current_version, expected_target)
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

fn queue_start(
    hub: &Hub,
    s: &Arc<Session>,
    st: &SessionState,
    entry: &SuspendedSession,
) -> Result<usize, String> {
    if !current(hub, s, st)
        || st.run.is_some()
        || st.handoff_queue.is_some()
        || st.text_base.conflicted()
        || hub.shutdown.is_cancelled()
        || !st.queue.is_empty()
    {
        return Err(format!(
            "session {} is busy or unavailable for restore",
            s.id
        ));
    }
    let ids: HashSet<_> = entry.queue.iter().map(|m| &m.id).collect();
    if ids.len() != entry.queue.len() {
        return Err(format!(
            "duplicate message id in queued handoff for {}",
            s.id
        ));
    }
    let len = st.messages.len();
    let Some(first) = st.messages.iter().position(|m| ids.contains(&m.id)) else {
        return Ok(len);
    };
    let exact = len - first == entry.queue.len()
        && st.messages[first..]
            .iter()
            .zip(&entry.queue)
            .all(|(m, q)| crate::session::same_handoff_message(m, q));
    if !exact
        || first
            < st.writable_from()
                .ok_or_else(|| format!("frozen prefix conflict in session {}", s.id))?
    {
        return Err(format!("queued message conflicts with history in {}", s.id));
    }
    Ok(first)
}

async fn check_queue_attachments(hub: &Hub, queue: &[Message]) -> anyhow::Result<()> {
    let mut keys = Vec::new();
    for m in queue {
        if m.role == Role::User && matches!(m.source, MessageSource::Human) {
            for p in &m.parts {
                if let Part::Image { image, .. } = p
                    && let Some(key) =
                        attachments::Key::parse(image).map_err(|e| anyhow::anyhow!(e.message()))?
                {
                    keys.push(key);
                }
            }
        }
    }
    if keys.is_empty() {
        return Ok(());
    }
    let store = hub.store.clone();
    tokio::task::spawn_blocking(move || {
        let depot = store.attachments().map_err(anyhow::Error::msg)?;
        for key in keys {
            depot.read(&key).map_err(|e| anyhow::anyhow!(e.message()))?;
        }
        Ok(())
    })
    .await
    .context("attachment validation task failed")?
}

async fn restore_session(
    hub: &Arc<Hub>,
    entry: &SuspendedSession,
    pt: Option<&PendingUpdateTool>,
    success: bool,
    error: Option<&str>,
) -> anyhow::Result<()> {
    ensure!(
        crate::store::valid_id(&entry.id),
        "invalid suspended session id"
    );
    let mut q_ids = HashSet::new();
    for m in &entry.queue {
        ensure!(
            crate::store::valid_id(&m.id) && q_ids.insert(&m.id),
            "invalid or duplicate queued message id in session {}",
            entry.id
        );
    }
    drop(q_ids);

    check_queue_attachments(hub, &entry.queue).await?;

    let session = if pt.is_some() {
        crate::ops::load_update_caller(hub, &entry.id)
            .await
            .map_err(anyhow::Error::msg)?
    } else {
        crate::ops::get_or_load(hub, &entry.id)
            .await
            .map_err(anyhow::Error::msg)?
    };

    let (wait, emitted_part) = {
        let mut st = session.lock();
        let first = queue_start(hub, &session, &st, entry).map_err(anyhow::Error::msg)?;
        let caller_index = if let Some(tool) = pt {
            ensure!(
                tool.session_id == entry.id && pending_matches(&st, tool, true),
                "pending update tool does not match restored session {}",
                entry.id
            );
            Some(
                st.find_message(&tool.message_id)
                    .context("missing pending update tool message")?,
            )
        } else {
            None
        };

        if !entry.queue.is_empty() {
            st.messages.truncate(first);
            st.queue.extend(entry.queue.iter().cloned());
            st.force_persist = true;
        }

        let part = if let (Some(tool), Some(index)) = (pt, caller_index) {
            let (state, out) = settle_pending_update_tool(tool, success, error);
            crate::engine::finish_tool_part(
                &mut st.messages[index].parts[tool.part_index],
                state,
                out,
            );
            Some(st.messages[index].parts[tool.part_index].clone())
        } else {
            None
        };

        let wait = if !entry.queue.is_empty() || part.is_some() {
            let wait = crate::ops::enqueue_checked_locked(hub, &session, &st, true, None)
                .map_err(anyhow::Error::msg)?;
            if !entry.queue.is_empty() {
                crate::engine::emit_queue(hub, &session, &st);
            }
            Some(wait)
        } else {
            None
        };
        (wait, part)
    };

    if let Some(wait) = wait {
        let committed = tokio::task::spawn_blocking(move || {
            matches!(
                wait.wait(crate::ops::SESSION_STOP_WAIT),
                Ok(crate::store::SaveResult::Committed)
            )
        })
        .await
        .context("session save waiter failed")?;
        ensure!(committed, "failed to persist restored session {}", entry.id);
    }

    ensure!(
        !hub.shutdown.is_cancelled() && !session.lock().text_base.conflicted(),
        "session {} cannot start after restore",
        entry.id
    );

    if let (Some(tool), Some(part)) = (pt, emitted_part) {
        hub.emit(
            &session.id,
            ref_proto::SessionEvent::Part {
                message_id: tool.message_id.clone(),
                index: tool.part_index,
                part,
            },
        );
        crate::engine::resume_run(hub, &session);
    } else {
        resume_by_kind(hub, &session, entry.kind.clone(), RestartCause::Update);
    }
    Ok(())
}

pub(crate) async fn load_suspended(
    hub: &Arc<Hub>,
    entry: SuspendedSession,
) -> Result<(Arc<Session>, ResumeKind), String> {
    if hub.shutdown.is_cancelled() || !hub.update.last_open_allowed() {
        return Err("Server is shutting down.".into());
    }
    if !crate::store::valid_id(&entry.id) {
        return Err("Invalid session id.".into());
    }
    let session = crate::ops::get_or_load(hub, &entry.id).await?;
    if hub.shutdown.is_cancelled() || !hub.update.last_open_allowed() {
        return Err("Server is shutting down.".into());
    }
    {
        let mut st = session.lock();
        let first = queue_start(hub, &session, &st, &entry)?;
        if !entry.queue.is_empty() {
            st.messages.truncate(first);
            st.queue.extend(entry.queue.iter().cloned());
            st.force_persist = true;
            if !crate::ops::persist_locked(hub, &session, &st, true) {
                return Err(format!("Failed to persist restored session {}.", entry.id));
            }
            crate::engine::emit_queue(hub, &session, &st);
        }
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

async fn restore_raw_sessions(
    hub: &Arc<Hub>,
    resume_file: &Path,
    raw: RawUpdateResume,
    update_succeeded: bool,
    error_text: Option<&str>,
) -> bool {
    let pending = raw
        .pending_update_tool
        .as_ref()
        .filter(|t| t.from_version == raw.updated_from && t.to_version == raw.updated_to);
    let mut seen_ids = HashSet::new();
    let mut had_failure = false;

    for (index, raw_entry) in raw.sessions.into_iter().enumerate() {
        let entry: SuspendedSession = match serde_json::from_str(raw_entry.get()) {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(
                    path = %resume_file.display(),
                    index,
                    line = e.line(),
                    column = e.column(),
                    category = ?e.classify(),
                    "skipping malformed suspended session entry"
                );
                had_failure = true;
                continue;
            }
        };
        if !seen_ids.insert(entry.id.clone()) {
            tracing::warn!(
                path = %resume_file.display(),
                session_id = %entry.id,
                "skipping duplicate suspended session entry"
            );
            continue;
        }
        let pt = pending.filter(|t| t.session_id == entry.id);
        if let Err(e) = restore_session(hub, &entry, pt, update_succeeded, error_text).await {
            tracing::warn!(
                path = %resume_file.display(),
                session_id = %entry.id,
                error = %e,
                "failed to restore suspended session; continuing with remaining sessions"
            );
            had_failure = true;
        }
    }

    if update_succeeded {
        hub.update.set_just_updated_from(Some(raw.updated_from));
        hub.broadcast_update_status(&hub.update.status_for(true));
    }
    had_failure
}

#[cfg(windows)]
async fn read_managed_handoff(
    hub: &Hub,
    dir: &Path,
    owner: &Identity,
    last: &Outcome,
    now_ms: i64,
) -> anyhow::Result<Option<(RawManagedResume, Option<ManagedResult>)>> {
    let resume_file = resume_path(dir);
    let bytes = match read_bounded(&resume_file, MAX_RESUME) {
        Ok(Some(b)) => b,
        Ok(None) => return Ok(None),
        Err(e) => {
            tracing::warn!(
                path = %resume_file.display(),
                error = %e,
                "failed to read managed update resume file"
            );
            return Err(e.into());
        }
    };
    let data: RawManagedResume = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                path = %resume_file.display(),
                line = e.line(),
                column = e.column(),
                category = ?e.classify(),
                "ignoring malformed managed update resume file"
            );
            archive_or_warn(&resume_file, "corrupt");
            return Err(e.into());
        }
    };
    if let Err(e) = verify_managed_resume(&data, owner, last, now_ms) {
        tracing::warn!(
            path = %resume_file.display(),
            error = %e,
            "ignoring invalid or expired managed update resume"
        );
        remove_or_warn(&resume_file);
        return Err(e);
    }

    let result_file = result_path(dir);
    let until = tokio::time::Instant::now() + FEEDBACK_WAIT;
    let feedback = loop {
        match read_bounded(&result_file, MAX_RESUME) {
            Ok(Some(rbytes)) => match serde_json::from_slice::<ManagedResult>(&rbytes) {
                Ok(fb) => match verify_result(&fb, owner, last, ref_proto::now_ms()) {
                    Ok(true) => break Some(fb),
                    Ok(false) => return Ok(None),
                    Err(e) => {
                        tracing::warn!(
                            path = %result_file.display(),
                            error = %e,
                            "managed restart feedback verification failed"
                        );
                        break None;
                    }
                },
                Err(e) => {
                    tracing::warn!(
                        path = %result_file.display(),
                        line = e.line(),
                        column = e.column(),
                        category = ?e.classify(),
                        "malformed managed restart feedback"
                    );
                    archive_or_warn(&result_file, "corrupt");
                    break None;
                }
            },
            Ok(None) => {
                match std::fs::symlink_metadata(&resume_file) {
                    Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                    Err(e) => {
                        tracing::warn!(
                            path = %resume_file.display(),
                            error = %e,
                            "failed to stat managed update resume while waiting for feedback"
                        );
                        return Err(e.into());
                    }
                    Ok(_) => {}
                }
                if tokio::time::Instant::now() >= until || hub.shutdown.is_cancelled() {
                    tracing::warn!(
                        path = %result_file.display(),
                        "timed out waiting for managed restart feedback"
                    );
                    break None;
                }
                tokio::time::sleep(super::apply::PROCESS_POLL_INTERVAL).await;
            }
            Err(e) => {
                tracing::warn!(
                    path = %result_file.display(),
                    error = %e,
                    "failed to read managed restart feedback"
                );
                break None;
            }
        }
    };

    Ok(Some((data, feedback)))
}

#[cfg(windows)]
async fn restore_managed_dir(hub: &Arc<Hub>, dir: &Path, owner: &Identity, last: &Outcome) -> bool {
    let Some((data, feedback)) =
        (match read_managed_handoff(hub, dir, owner, last, ref_proto::now_ms()).await {
            Ok(v) => v,
            Err(_) => return false,
        })
    else {
        return false;
    };

    let success = feedback.as_ref().is_some_and(|r| {
        restart_succeeded(last, r, ref_proto::APP_VERSION, &data.resume.updated_to)
    });
    let error_text = if success {
        None
    } else {
        let message = feedback
            .as_ref()
            .and_then(|r| r.error.clone())
            .unwrap_or_else(|| "Automatic restart not confirmed for this instance".into());
        hub.update.set_post_update_error(message.clone());
        hub.broadcast_update_status(&hub.update.status_for(true));
        Some(message)
    };

    let resume_file = resume_path(dir);
    let result_file = result_path(dir);
    let claimed_resume = match claim_file(&resume_file) {
        Ok(Some(path)) => path,
        Ok(None) => return false,
        Err(e) => {
            tracing::warn!(
                path = %resume_file.display(),
                error = %e,
                "failed to claim managed update resume file"
            );
            return false;
        }
    };
    let had_failure = restore_raw_sessions(
        hub,
        &claimed_resume,
        data.resume,
        success,
        error_text.as_deref(),
    )
    .await;
    if had_failure {
        archive_or_warn(&claimed_resume, "partial");
    } else {
        remove_or_warn(&claimed_resume);
    }
    remove_or_warn(&result_file);
    true
}

/// Inspects any post-update handoff files on startup and restores suspended sessions
/// independently. Missing files return immediately without creating locks or directories.
pub async fn restore_after_update(hub: &Arc<Hub>) {
    restore_after_update_at(hub, ref_proto::now_ms()).await;
}

async fn restore_after_update_at(hub: &Arc<Hub>, now_ms: i64) {
    let Some(state_dir) = hub.opts.state_dir.as_deref() else {
        return;
    };

    #[cfg(windows)]
    match hub.update.cached_scope() {
        Ok(Some(owner)) => {
            let last = match txn::last(&owner) {
                Ok(Some(last)) => last,
                Ok(None) => return,
                Err(e) => {
                    tracing::warn!(error = %e, "failed to read last managed update outcome");
                    return;
                }
            };
            let dir = match handoff_dir(state_dir, owner.install_id, last.tx_id) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(error = %e, "invalid managed update handoff path");
                    return;
                }
            };
            let _ = restore_managed_dir(hub, &dir, &owner, &last).await;
            return;
        }
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(error = %e, "skipping managed update restore check");
            return;
        }
    }

    let resume_file = resume_path(state_dir);
    let result_file = result_path(state_dir);

    let (resume_read, result_read) = tokio::task::spawn_blocking({
        let resume_file = resume_file.clone();
        let result_file = result_file.clone();
        move || {
            (
                claim_and_read(&resume_file, MAX_RESUME),
                claim_and_read(&result_file, MAX_RESUME),
            )
        }
    })
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "update handoff read task failed");
        (Ok(None), Ok(None))
    });

    let mut claimed_result = None;
    let parsed_result: Option<UpdateResultFile> = match result_read {
        Ok(Some((claimed, bytes))) => match serde_json::from_slice::<UpdateResultFile>(&bytes) {
            Ok(res) if is_fresh(res.created_at_ms, now_ms) => {
                claimed_result = Some(claimed);
                Some(res)
            }
            Ok(_) => {
                tracing::warn!(
                    path = %result_file.display(),
                    "ignoring expired update result file"
                );
                remove_or_warn(&claimed);
                None
            }
            Err(e) => {
                tracing::warn!(
                    path = %result_file.display(),
                    line = e.line(),
                    column = e.column(),
                    category = ?e.classify(),
                    "ignoring malformed update result file"
                );
                archive_or_warn(&claimed, "corrupt");
                None
            }
        },
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(
                path = %result_file.display(),
                error = %e,
                "failed to read update result file"
            );
            None
        }
    };

    let (claimed_resume, resume_bytes) = match resume_read {
        Ok(Some(v)) => v,
        Ok(None) => {
            if let Some(res) = parsed_result {
                tracing::warn!("previous update reported an error");
                hub.update.set_post_update_error(res.error);
                hub.broadcast_update_status(&hub.update.status_for(true));
            }
            if let Some(claimed) = claimed_result {
                remove_or_warn(&claimed);
            }
            return;
        }
        Err(e) => {
            tracing::warn!(
                path = %resume_file.display(),
                error = %e,
                "failed to read update resume file"
            );
            if let Some(res) = parsed_result {
                tracing::warn!("previous update reported an error");
                hub.update.set_post_update_error(res.error);
                hub.broadcast_update_status(&hub.update.status_for(true));
            }
            if let Some(claimed) = claimed_result {
                remove_or_warn(&claimed);
            }
            return;
        }
    };

    let raw: RawUpdateResume = match serde_json::from_slice(&resume_bytes) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                path = %resume_file.display(),
                line = e.line(),
                column = e.column(),
                category = ?e.classify(),
                "ignoring malformed update resume file"
            );
            archive_or_warn(&claimed_resume, "corrupt");
            if let Some(res) = parsed_result {
                hub.update.set_post_update_error(res.error);
                hub.broadcast_update_status(&hub.update.status_for(true));
            }
            if let Some(claimed) = claimed_result {
                remove_or_warn(&claimed);
            }
            return;
        }
    };

    if !is_fresh(raw.created_at_ms, now_ms) {
        tracing::warn!(
            path = %resume_file.display(),
            "ignoring expired update resume file"
        );
        remove_or_warn(&claimed_resume);
        if let Some(claimed) = claimed_result {
            remove_or_warn(&claimed);
        }
        return;
    }

    let (had_error, error_text) = match parsed_result {
        Some(res)
            if versions_match(&res.from_version, &raw.updated_from)
                && versions_match(&res.to_version, &raw.updated_to) =>
        {
            tracing::warn!("previous update reported an error");
            hub.update.set_post_update_error(res.error.clone());
            hub.broadcast_update_status(&hub.update.status_for(true));
            (true, Some(res.error))
        }
        Some(_) => {
            tracing::warn!(
                path = %result_file.display(),
                "ignoring update result file whose versions do not match resume"
            );
            (false, None)
        }
        None => (false, None),
    };

    let update_succeeded =
        should_mark_just_updated(had_error, ref_proto::APP_VERSION, &raw.updated_to);

    let had_failure = restore_raw_sessions(
        hub,
        &claimed_resume,
        raw,
        update_succeeded,
        error_text.as_deref(),
    )
    .await;

    if had_failure {
        archive_or_warn(&claimed_resume, "partial");
    } else {
        remove_or_warn(&claimed_resume);
    }
    if let Some(claimed) = claimed_result {
        remove_or_warn(&claimed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{PendingPerm, PendingQuestion};
    use ref_config::Config;
    use ref_proto::{PermissionRequest, Question, QuestionRequest, SessionInfo, UpdatePhase};
    use serde_json::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = crate::attachments::tests::fixture_temp().join(format!(
            "ref-update-resume-{name}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ));
        std::fs::create_dir(&dir).unwrap();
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

    fn receiver(dir: &Path) -> Arc<Hub> {
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.is_mock = true;
        opts.config_loader = Arc::new(|_| Config::default());
        opts.state_dir = Some(dir.join("state"));
        Hub::new(opts)
    }

    fn queued_fixture() -> (PathBuf, Arc<Hub>, Arc<Session>, Message) {
        let dir = temp_dir("queued");
        let hub = Hub::new(crate::HubOptions::new(dir.join("data")));
        let s = test_session("ses_queued", "/", SessionStatus::Idle, vec![]);
        hub.insert_session(s.clone());
        let image = hub
            .store
            .attachments()
            .unwrap()
            .publish(attachments::tests::picture())
            .unwrap();
        let msg = user_message(MessageSource::Human, "queued".into(), vec![image]);
        s.lock().queue.push_back(msg.clone());
        (dir, hub, s, msg)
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

        // Legacy JSON without `kind` or `pending_update_tool`, and with explicit inline nulls.
        let legacy = r#"{
            "created_at_ms": 1760000000000,
            "updated_from": "0.2.5",
            "updated_to": "0.2.6",
            "pending_update_tool": null,
            "sessions": [{
                "id": "ses_legacy",
                "queue": [{
                    "id": "msg_a",
                    "role": "user",
                    "time": 1,
                    "goal_context": null,
                    "parts": [{"type": "text", "text": "q"}]
                }]
            }]
        }"#;
        let parsed: UpdateResume = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.sessions.len(), 1);
        assert_eq!(parsed.sessions[0].kind, ResumeKind::None);
        assert_eq!(parsed.pending_update_tool, None);
        assert!(parsed.sessions[0].queue[0].goal_context.is_none());
    }

    #[tokio::test]
    async fn empty_state_dir_creates_no_update_files_or_locks() {
        let dir = temp_dir("empty-state");
        let state = dir.join("state");
        let hub = receiver(&dir);
        assert!(!state.exists());

        restore_after_update(&hub).await;

        assert!(!state.exists());
        assert!(hub.update.last_open_allowed());
        assert!(!hub.update.is_busy());
        assert!(hub.update.session_edit().is_ok());

        // Also when state dir exists and is empty: zero files created.
        std::fs::create_dir(&state).unwrap();
        restore_after_update(&hub).await;
        assert_eq!(std::fs::read_dir(&state).unwrap().count(), 0);
        assert!(hub.update.last_open_allowed());
        assert!(!hub.update.is_busy());

        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn corrupt_expired_and_unreadable_handoff_never_blocks_operations() {
        let dir = temp_dir("nonblocking");
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let hub = receiver(&dir);

        // 1. Corrupt JSON is archived and never blocks edits or last_open.
        std::fs::write(resume_path(&state), b"{not-valid-json").unwrap();
        restore_after_update(&hub).await;
        assert!(!resume_path(&state).exists());
        assert!(hub.update.last_open_allowed());
        assert!(!hub.update.is_busy());
        assert!(hub.update.session_edit().is_ok());

        // 2. Expired JSON is removed and never blocks.
        let now = ref_proto::now_ms();
        let expired = UpdateResume {
            created_at_ms: now - RESUME_TTL_MS - 10_000,
            updated_from: "0.2.6".into(),
            updated_to: ref_proto::APP_VERSION.into(),
            sessions: vec![],
            pending_update_tool: None,
        };
        write_resume(&state, &expired).unwrap();
        restore_after_update_at(&hub, now).await;
        assert!(!resume_path(&state).exists());
        assert!(hub.update.status_for(true).just_updated_from.is_none());
        assert!(hub.update.last_open_allowed());
        assert!(!hub.update.is_busy());
        assert!(hub.update.session_edit().is_ok());

        // 3. Unreadable resume file (Unix 0o000) logs warn and never blocks.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = resume_path(&state);
            std::fs::write(&path, b"{}").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            restore_after_update(&hub).await;
            assert!(hub.update.last_open_allowed());
            assert!(!hub.update.is_busy());
            assert!(hub.update.session_edit().is_ok());
            if path.exists() {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
                std::fs::remove_file(&path).unwrap();
            }
        }

        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn partial_session_failures_and_malformed_entries_do_not_block_other_sessions() {
        let dir = temp_dir("partial");
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let cwd = dir.to_string_lossy().to_string();

        // Seed sessions A and C in the store; omit B so B fails to load, and create D with a missing blob.
        let stub_missing = {
            let hub = receiver(&dir);
            for sid in ["ses_a", "ses_c", "ses_d"] {
                let s = test_session(
                    sid,
                    &cwd,
                    SessionStatus::Idle,
                    vec![user_message(MessageSource::Human, "history".into(), vec![])],
                );
                hub.store.save(s.persisted());
            }
            let stub = hub
                .store
                .attachments()
                .unwrap()
                .publish(attachments::tests::picture())
                .unwrap();
            hub.store.flush().unwrap();
            hub.store.close().unwrap();
            // Delete the blob file so ses_d's queued image is missing.
            let hex = stub
                .id
                .as_deref()
                .unwrap()
                .strip_prefix("blob:v1:")
                .unwrap();
            std::fs::remove_file(
                dir.join("data/attachments")
                    .join(&hex[..2])
                    .join(&hex[2..4])
                    .join(format!("{}.png", &hex[4..])),
            )
            .unwrap();
            stub
        };

        let msg_d = user_message(
            MessageSource::Human,
            "broken-img".into(),
            vec![stub_missing],
        );
        let now = ref_proto::now_ms();
        let raw_json = json!({
            "created_at_ms": now,
            "updated_from": "0.2.6",
            "updated_to": ref_proto::APP_VERSION,
            "sessions": [
                { "id": "ses_a", "queue": [], "kind": { "kind": "none" } },
                { "id": "ses_a", "queue": [], "kind": { "kind": "none" } },
                { "id": "ses_b_missing", "queue": [], "kind": { "kind": "none" } },
                "not-a-valid-session-object",
                { "id": "ses_d", "queue": [msg_d], "kind": { "kind": "none" } },
                { "id": "ses_c", "queue": [], "kind": { "kind": "none" } }
            ]
        });
        std::fs::write(resume_path(&state), serde_json::to_vec(&raw_json).unwrap()).unwrap();

        let hub = receiver(&dir);
        restore_after_update(&hub).await;

        // A and C restored cleanly; B (missing DB row), malformed entry, and D (missing blob) skipped.
        assert!(hub.session("ses_a").is_some());
        assert!(hub.session("ses_c").is_some());
        assert!(hub.session("ses_b_missing").is_none());
        assert!(hub.session("ses_d").is_none());
        assert!(!resume_path(&state).exists());
        assert!(hub.update.last_open_allowed());
        assert!(!hub.update.is_busy());
        assert_eq!(
            hub.update.status_for(true).just_updated_from.as_deref(),
            Some("0.2.6")
        );

        // Second startup sees no active resume file and does not re-schedule A or C.
        crate::ops::shutdown_all(&hub).await;
        hub.store.close().unwrap();
        drop(hub);

        let second = receiver(&dir);
        restore_after_update(&second).await;
        assert!(second.sessions().is_empty());
        assert!(second.update.status_for(true).just_updated_from.is_none());
        second.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn failed_handoff_preserves_arrivals_without_duplicate_delivery() {
        let dir = temp_dir("handoff-queue");
        let hub = Hub::new(crate::HubOptions::new(dir.join("data")));
        let s = test_session("ses_queue", "/", SessionStatus::Idle, vec![]);
        hub.insert_session(s.clone());
        let make = |text: &str| user_message(MessageSource::Human, text.into(), vec![]);
        let delivered = make("delivered");
        s.lock().queue.extend([delivered.clone(), make("held")]);
        let result = suspend_with(&hub, "1", "2", None, |_| {
            {
                let mut st = s.lock();
                st.messages.push(delivered);
                st.queue.push_back(make("later"));
            }
            crate::ops::persist(&hub, &s);
            anyhow::bail!("simulated publication failure")
        });
        assert!(result.is_err());
        let saved = hub.store.load(&s.id).unwrap();
        let order: Vec<_> = saved.messages.iter().map(Message::raw_text).collect();
        assert_eq!(order, ["delivered", "held", "later"]);
        assert_eq!(s.lock().queue.len(), 2);
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn close_cannot_overtake_handoff() {
        use ref_proto::Request;
        let (dir, hub, s, msg) = queued_fixture();
        let held = suspend_for_apply(&hub, &dir, "1", "2", None).unwrap();
        let conn = hub.add_conn();
        conn.lock().hello = true;
        let close = Request::Close {
            session_id: s.id.clone(),
        };
        let delete = Request::Delete {
            session_id: s.id.clone(),
        };
        for request in [close, delete] {
            assert!(crate::api::handle(&hub, &conn, request).await.is_err());
        }
        assert!(crate::stash::stash_all(&hub, None).await.is_err());
        crate::ops::persist(&hub, &s);
        assert!(hub.store.load_message(&s.id, &msg.id).unwrap().is_some());
        held.rollback().unwrap();
        assert!(!resume_path(&dir).exists());
        assert!(Arc::ptr_eq(&s, &hub.session(&s.id).unwrap()));
        assert_eq!(s.lock().queue.len(), 1);
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn finished_run_resumes_queue_once() {
        let (dir, hub, s, msg) = queued_fixture();
        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::engine::start_custom_run(&hub, &s, move |_, _, _| async move {
            rx.await.unwrap();
        })
        .unwrap();
        let first = s.lock().last_run_id.unwrap();
        let held = suspend_for_apply(&hub, &dir, "1", "2", None).unwrap();
        tx.send(()).unwrap();
        assert!(crate::engine::wait_idle(&s, std::time::Duration::from_secs(5)).await);
        assert!(hub.store.load_message(&s.id, &msg.id).unwrap().is_some());
        held.rollback().unwrap();
        assert_ne!(s.lock().last_run_id, Some(first));
        assert!(s.lock().run.is_some());
        assert_eq!(s.lock().queue.len(), 1);
        crate::ops::shutdown_all(&hub).await;
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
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
        let mut running = user_message(MessageSource::Human, String::new(), vec![]);
        running.role = Role::Assistant;
        running.id = "msg_u".into();
        running.parts = vec![Part::Tool {
            call_id: "call_u".into(),
            name: "ref_update".into(),
            purpose: "apply".into(),
            input: json!({"action":"apply"}),
            raw_input: r#"{"action":"apply"}"#.into(),
            state: ToolState::Running,
            output: None,
            meta: None,
            images: vec![],
            time: 1,
            time_end: None,
            run_at: None,
            provider_data: None,
        }];
        let s_updater = test_session("ses_updater", &cwd, SessionStatus::Running, vec![running]);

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
        let suspended = suspend_for_apply(&hub, &state_dir, "0.2.6", "0.2.7", Some(pt.clone()))
            .unwrap()
            .commit();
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
    async fn closed_update_caller_does_not_discard_other_queues() {
        let dir = temp_dir("closed-caller");
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(dir.join("state"));
        let hub = Hub::new(opts);
        let cwd = dir.to_string_lossy();
        let caller = test_session("ses_a", &cwd, SessionStatus::Running, vec![]);
        let waiting = test_session("ses_b", &cwd, SessionStatus::Idle, vec![]);
        let message = user_message(MessageSource::Human, "queued".into(), vec![]);
        waiting.lock().queue.push_back(message.clone());
        hub.insert_session(caller.clone());
        hub.insert_session(waiting.clone());
        let pending = PendingUpdateTool {
            session_id: caller.id.clone(),
            message_id: "msg_a".into(),
            call_id: "call_a".into(),
            part_index: 0,
            from_version: "1".into(),
            to_version: "2".into(),
        };
        caller.lock().closed = true;
        let failed = suspend_with(&hub, "1", "2", Some(pending.clone()), |snapshot| {
            assert!(snapshot.pending_update_tool.is_none());
            anyhow::bail!("publication failed before GO")
        });
        assert!(failed.is_err());
        assert_eq!(waiting.lock().queue.front().unwrap().id, message.id);
        assert!(hub.remove_session(&caller.id).is_some());
        let snapshot = suspend_with(&hub, "1", "2", Some(pending), |snapshot| {
            assert!(snapshot.pending_update_tool.is_none());
            assert_eq!(snapshot.sessions.len(), 1);
            assert_eq!(snapshot.sessions[0].id, waiting.id);
            Ok(())
        })
        .unwrap();
        assert!(waiting.lock().queue.is_empty());
        let entries = snapshot.commit().sessions;
        assert!(load_suspended(&hub, entries[0].clone()).await.is_err());
        assert!(waiting.lock().queue.is_empty());
        crate::ops::shutdown_all(&hub).await;
        hub.store.close().expect("close departing store");
        let hub = receiver(&dir);
        let waiting = test_session("ses_b", &cwd, SessionStatus::Idle, vec![]);
        hub.insert_session(waiting.clone());
        for entry in entries {
            load_suspended(&hub, entry).await.unwrap();
        }
        assert!(hub.session(&caller.id).is_none());
        assert_eq!(waiting.lock().queue.len(), 1);
        assert!(waiting.lock().queue.front().unwrap().id == message.id);
        crate::ops::shutdown_all(&hub).await;
        hub.store.close().expect("close test session store");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn restore_after_update_settles_pending_tool_success_and_failure() {
        async fn run_case(
            name: &str,
            updated_to: &str,
            result: Option<(&str, &str, &str)>,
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
            if let Some((from, to, err)) = result {
                write_result(
                    &state_dir,
                    &UpdateResultFile {
                        created_at_ms: now,
                        from_version: from.into(),
                        to_version: to.into(),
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

        // 2. Failure with matching update-result.json error file.
        let (st_err, out_err, phase_err, just_err) = run_case(
            "settle-err",
            "0.2.7",
            Some(("0.2.6", "0.2.7", "file locked")),
        )
        .await;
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

        // 4. Stale update-result.json with mismatched versions does not poison a matching update.
        let (st_stale, _out_stale, _phase_stale, just_stale) = run_case(
            "settle-stale-result",
            ref_proto::APP_VERSION,
            Some(("0.1.0", "0.2.0", "old error")),
        )
        .await;
        assert_eq!(st_stale, ToolState::Done);
        assert_eq!(just_stale.as_deref(), Some("0.2.6"));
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

    #[cfg(all(windows, ref_setup_fixture))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claim_managed_once() -> anyhow::Result<()> {
        let base = Path::new(env!("REF_SETUP_FIXTURE_ROOT")).join("handoff");
        let owner = super::super::fixture_owner(&base.join("ref"));
        let last = txn::last(&owner)?.unwrap();
        assert_eq!(last.decision, Decision::Committed);
        let state = base.join("claim-state");
        std::fs::create_dir(&state)?;
        let dir = handoff_dir(&state, owner.install_id, last.tx_id)?;
        let root = temp_dir("claim-managed");
        let hub = receiver(&root);

        // Missing resume returns false without creating any files or directories.
        assert!(!restore_managed_dir(&hub, &dir, &owner, &last).await);
        assert!(!dir.exists());

        let now = ref_proto::now_ms();
        let resume = ManagedResume {
            install_id: owner.install_id,
            tx_id: last.tx_id,
            resume: UpdateResume {
                created_at_ms: now,
                updated_from: last.from_version.clone(),
                updated_to: last.to_version.clone(),
                sessions: Vec::new(),
                pending_update_tool: None,
            },
        };
        let mut feedback = ManagedResult {
            install_id: owner.install_id,
            tx_id: last.tx_id,
            created_at_ms: now,
            from_version: last.from_version.clone(),
            to_version: last.to_version.clone(),
            decision: Some(last.decision),
            restart: Restart::Failed,
            receiver: None,
            error: Some("Update committed but restart failed".into()),
        };

        // Result validation rejects mismatched version / expired timestamps.
        feedback.to_version.push('x');
        assert!(verify_result(&feedback, &owner, &last, now).is_err());
        assert_eq!(feedback.to_version.pop(), Some('x'));
        feedback.created_at_ms -= RESUME_TTL_MS + 1;
        assert!(verify_result(&feedback, &owner, &last, now).is_err());
        feedback.created_at_ms = now;
        assert!(verify_result(&feedback, &owner, &last, now)?);

        write_managed_resume(&dir, &resume)?;
        write_managed_result(&dir, &feedback)?;
        assert!(restore_managed_dir(&hub, &dir, &owner, &last).await);
        assert!(!resume_path(&dir).exists());
        assert!(!result_path(&dir).exists());
        // Consumed once: a second restore finds nothing.
        assert!(!restore_managed_dir(&hub, &dir, &owner, &last).await);

        hub.store.close().map_err(anyhow::Error::msg)?;
        drop(hub);
        std::fs::remove_dir_all(root)?;
        std::fs::remove_dir_all(state)?;
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn restart_feedback_precedes_success() {
        let mut last = Outcome {
            tx_id: Id([1; 16]),
            decision: Decision::Committed,
            failure: None,
            from_version: "1.0.0".into(),
            to_version: "2.0.0".into(),
        };
        let mut result = ManagedResult {
            install_id: Id([2; 16]),
            tx_id: last.tx_id,
            created_at_ms: ref_proto::now_ms(),
            from_version: last.from_version.clone(),
            to_version: last.to_version.clone(),
            decision: Some(Decision::Committed),
            restart: Restart::Failed,
            receiver: Some((std::process::id(), 1)),
            error: Some("frontend failed".into()),
        };
        let version = "2.0.0";
        assert!(!restart_succeeded(&last, &result, version, version));
        result.restart = Restart::Started;
        assert!(!restart_succeeded(&last, &result, version, version));
        result.error = None;
        assert!(restart_succeeded(&last, &result, version, version));
        result.receiver = None;
        assert!(!restart_succeeded(&last, &result, version, version));
        last.decision = Decision::RolledBack;
        assert!(!restart_succeeded(&last, &result, version, version));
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_restore_after_update_claims_once() {
        let dir = temp_dir("claim-race");
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let cwd = dir.to_string_lossy().to_string();

        let make_hub = |name: &str| {
            let data_dir = dir.join(name);
            let mut opts = crate::HubOptions::new(data_dir);
            opts.home = None;
            opts.is_mock = true;
            opts.config_loader = Arc::new(|_| Config::default());
            opts.state_dir = Some(state_dir.clone());
            let hub = Hub::new(opts);
            let s = test_session(
                "ses_race",
                &cwd,
                SessionStatus::Idle,
                vec![user_message(MessageSource::Human, "hi".into(), vec![])],
            );
            hub.store.save(s.persisted());
            hub.store.flush().unwrap();
            hub
        };
        let hub_a = make_hub("data_a");
        let hub_b = make_hub("data_b");

        let resume = UpdateResume {
            created_at_ms: ref_proto::now_ms(),
            updated_from: "0.2.6".into(),
            updated_to: ref_proto::APP_VERSION.into(),
            sessions: vec![SuspendedSession {
                id: "ses_race".into(),
                queue: vec![],
                kind: ResumeKind::Continue,
            }],
            pending_update_tool: None,
        };
        write_resume(&state_dir, &resume).unwrap();

        tokio::join!(restore_after_update(&hub_a), restore_after_update(&hub_b));

        let restored = usize::from(hub_a.session("ses_race").is_some())
            + usize::from(hub_b.session("ses_race").is_some());
        assert_eq!(
            restored, 1,
            "exactly one startup may claim and replay resume"
        );
        assert!(!resume_path(&state_dir).exists());

        crate::ops::shutdown_all(&hub_a).await;
        crate::ops::shutdown_all(&hub_b).await;
        hub_a.store.close().unwrap();
        hub_b.store.close().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
