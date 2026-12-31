//! Agent loop: prompt submission, LLM streaming with retry, tool batch execution
//! (permission, delay, abort), must_report reminders, compaction hand-off.

use crate::convert::{ChatDraft, ErrorScope, draft, parse_tool_input, partial_purpose};
use crate::hub::Hub;
use crate::session::{
    PendingDelay, PendingPerm, PermReply, REMINDER_PREFIX, RunHandle, Session, SessionState,
    cancel_unfinished, new_message, user_message,
};
use crate::toolset::{self, Entry, Kind};
use crate::util::lock;
use ref_config::{Action, Config};
use ref_llm::{ApiKind, AssistantBlock, BlockKind, LlmError, Model, Provider, StreamEvent};
use ref_proto::{
    Delta, Message, MessageSource, ModelRef, NotifyKind, Part, PermissionRequest, Role,
    SessionEvent, SessionStatus, ToolState, now_ms,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;

pub(crate) const CANCELLED_OUTPUT: &str = "Cancelled by user.";

/// Error text stored on an assistant message whose turn was aborted.
pub(crate) const ABORTED_ERROR: &str = "Aborted";
/// Error text of a turn or compaction that was aborted.
pub(crate) const ABORTED: &str = "aborted";
const MAX_REMINDERS: u32 = 3;

/// Characters of the first user line used as the provisional session title.
const TITLE_MAX_CHARS: usize = 50;

/// Characters of a provider error shown in the retry status.
const SHORT_ERROR_CHARS: usize = 500;

/// Characters of the raw tool arguments quoted in a parse error.
const MAX_RAW_ARGS_IN_ERROR: usize = 2000;

/// Longest pre-execution delay of a tool, in seconds.
const MAX_TOOL_DELAY_SECS: f64 = 86_400.0;

/// How long a cancelled tool gets to finish before it is aborted.
const TOOL_CANCEL_GRACE: Duration = Duration::from_secs(5);

/// `meta` key that carries the live output of a running tool.
const LIVE_OUTPUT_KEY: &str = "live_output";

/// The live output buffer is cut to `LIVE_OUTPUT_BUFFER_KEEP` bytes once it grows past this.
const LIVE_OUTPUT_BUFFER_MAX: usize = 16 * 1024;
const LIVE_OUTPUT_BUFFER_KEEP: usize = 8 * 1024;

/// Bytes of the output tail shown while a tool runs.
const LIVE_OUTPUT_TAIL: usize = 4096;

/// Minimum time between two live output updates.
const LIVE_OUTPUT_INTERVAL: Duration = Duration::from_millis(200);

/// Stop reasons of a finished response (normalized by `ref_llm`).
const STOP_END: &str = "stop";
const STOP_TOOL_CALLS: &str = "tool_calls";
const STOP_END_TURN: &str = "end_turn";
const STOP_LENGTH: &str = "length";
/// Largest exponent of the retry backoff, so `2^n` stays finite.
pub(crate) const MAX_BACKOFF_EXPONENT: u32 = 40;
/// Largest relative jitter applied to a retry delay.
pub(crate) const JITTER_FRACTION: f64 = 0.2;

/// Everything needed for one LLM request.
pub(crate) struct Prep {
    pub(crate) cfg: Arc<Config>,
    pub(crate) provider: Provider,
    pub(crate) model: Model,
    pub(crate) model_ref: ModelRef,
    pub(crate) agent: String,
    cwd: String,
    pub(crate) system: Vec<String>,
    pub(crate) tools: Vec<Entry>,
}

enum Outcome {
    Done,
    Aborted,
    Failed(String),
}

/// Identifies a specific tool call part inside a session message.
#[derive(Debug, Clone)]
pub(crate) struct ToolCallRef {
    pub message_id: String,
    pub call_id: String,
    pub part_index: usize,
}
// ---------------------------------------------------------------------------
// Submission / run lifecycle
// ---------------------------------------------------------------------------

/// Deliver a user-role message. Idle sessions start a run; busy ones queue it until the next
/// safe point. Returns true when queued.
pub fn submit(hub: &Arc<Hub>, s: &Arc<Session>, msg: Message) -> bool {
    let queued = submit_locked(hub, s, &mut s.lock(), msg);
    crate::ops::persist(hub, s);
    queued
}

fn live(hub: &Hub, s: &Arc<Session>, st: &SessionState) -> bool {
    !st.closed
        && !hub.shutdown.is_cancelled()
        && hub.session(&s.id).is_some_and(|now| Arc::ptr_eq(&now, s))
}

/// Commit the prepared config and the human message under the same live session lock.
pub(crate) fn submit_prompt(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    msg: Message,
    plan: crate::api::PromptPlan,
) -> Result<bool, crate::api::ApiError> {
    let queued = {
        let mut st = s.lock();
        crate::ops::check_reload(hub, s, &st, &plan.before)?;
        if plan.changed {
            st.cfg = plan.loaded;
            st.system = None;
            st.invalidate_route();
        }
        crate::goal::remember_fresh_text(&mut st, &msg);
        let queued = submit_locked(hub, s, &mut st, msg);
        if plan.changed {
            hub.mcp.start_servers(&st.cfg);
        }
        queued
    };
    crate::ops::persist(hub, s);
    Ok(queued)
}

fn queue_submission(hub: &Hub, s: &Arc<Session>, st: &SessionState) -> bool {
    st.run.is_some() || crate::ops::update_held(hub, s, st)
}

#[must_use]
pub(crate) struct PeerAccepted {
    pub(crate) queued: bool,
}

/// Under both session locks. The ledger is a leaf: no lookup, emission,
/// persistence or spawning under it. Admission failures leave no entry.
pub(crate) fn submit_peer_locked(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    st: &mut SessionState,
    msg: Message,
    record: Option<crate::hub::PeerRecord>,
) -> Result<PeerAccepted, String> {
    const REJECTED: &str = "Message was not accepted.";
    crate::api::editable(hub, s, st).map_err(|_| REJECTED)?;
    if st.handoff_queue.is_some()
        || st.writable_from().is_none()
        || msg.role != Role::User
        || st.messages.iter().chain(&st.queue).any(|m| m.id == msg.id)
    {
        return Err(REJECTED.into());
    }
    let queued = queue_submission(hub, s, st);
    let accept = |st: &mut SessionState, msg| {
        if queued {
            st.queue.push_back(msg);
        } else {
            st.push_message(msg);
        }
    };
    match (&msg.source, record) {
        (
            MessageSource::Peer {
                from_id, msg_id, ..
            },
            Some(mut rec),
        ) if *msg_id == msg.id
            && *from_id == rec.from_id
            && rec.to_id == s.id
            && rec.to_name == st.info.name =>
        {
            let mut ledger = lock(&hub.peer_msgs);
            let std::collections::hash_map::Entry::Vacant(entry) = ledger.entry(msg.id.clone())
            else {
                return Err(REJECTED.into());
            };
            rec.time = now_ms();
            accept(st, msg);
            entry.insert(rec);
        }
        (MessageSource::Spawn { .. }, None) => accept(st, msg),
        _ => return Err(REJECTED.into()),
    }
    Ok(PeerAccepted { queued })
}

/// The sender lock is gone but the target lock has never been released.
pub(crate) fn announce_peer_locked(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    st: &mut SessionState,
    accepted: PeerAccepted,
) {
    let tail = if accepted.queued {
        st.queue.back()
    } else {
        st.messages.last()
    };
    let msg = tail.expect("accepted message").clone();
    maybe_title(hub, s, st, &msg);
    if accepted.queued {
        emit_queue(hub, s, st);
    } else {
        hub.emit_message(&s.id, &msg);
        start_run_locked(hub, s, st);
    }
}

fn submit_locked(hub: &Arc<Hub>, s: &Arc<Session>, st: &mut SessionState, msg: Message) -> bool {
    maybe_title(hub, s, st, &msg);
    if queue_submission(hub, s, st) {
        st.queue.push_back(msg);
        emit_queue(hub, s, st);
        true
    } else {
        hub.emit_message(&s.id, &msg);
        st.push_message(msg);
        start_run_locked(hub, s, st);
        false
    }
}

/// Compare the prompt bindings restored outside the session lock.
pub(crate) fn same_prompt(a: &Message, b: &Message) -> bool {
    fn bindings(m: &Message) -> impl Iterator<Item = (usize, &ref_proto::ImageData, Option<&str>)> {
        m.parts.iter().enumerate().filter_map(|(i, p)| match p {
            Part::Image { image, name } => Some((i, image, name.as_deref())),
            _ => None,
        })
    }
    fn text(m: &Message) -> impl Iterator<Item = (usize, &str)> {
        m.parts.iter().enumerate().filter_map(|(i, p)| match p {
            Part::Text { text, .. } => Some((i, text.as_str())),
            _ => None,
        })
    }
    a.id == b.id
        && a.role == b.role
        && a.source == b.source
        && bindings(a).eq(bindings(b))
        && (a.role != Role::User || text(a).eq(text(b)))
}

/// Withdraw a queued message before it is delivered. Returns `None` when it is no longer queued
/// (already delivered, or unknown). The queue is drained under the same lock, so a message is
/// either removed here or delivered, never both.
pub(crate) fn remove_queued(
    hub: &Arc<Hub>,
    conn: &Arc<crate::hub::Conn>,
    s: &Arc<Session>,
    expected: &Message,
    window: u64,
) -> Option<Message> {
    let removed = {
        let mut st = s.lock();
        if st.window_start_seq != window
            || crate::api::editable(hub, s, &st).is_err()
            || !crate::api::can_restore(conn)
        {
            return None;
        }
        let crate::session::MidLocation::Queued(index) = st.unique_mid(&expected.id)? else {
            return None;
        };
        if !same_prompt(&st.queue[index], expected) {
            return None;
        }
        let removed = st.queue.remove(index)?;
        if let Some((_, _, id, _)) = &st.fresh_goal_text
            && *id == removed.id
        {
            st.fresh_goal_text = None;
        }
        emit_queue(hub, s, &st);
        crate::ops::persist_locked(hub, s, &st, false);
        removed
    };
    Some(removed)
}

/// Append a message without starting a run (shell output on an idle session).
pub(crate) fn append_only(hub: &Arc<Hub>, s: &Arc<Session>, msg: Message) {
    let mut st = s.lock();
    if st.closed || !crate::ops::registered(hub, s) {
        return;
    }
    append_only_locked(hub, s, &mut st, msg);
    crate::ops::persist_locked(hub, s, &st, false);
}

pub(crate) fn append_only_locked(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    st: &mut SessionState,
    msg: Message,
) {
    if queue_submission(hub, s, st) {
        st.queue.push_back(msg);
        emit_queue(hub, s, st);
    } else {
        hub.emit_message(&s.id, &msg);
        st.push_message(msg);
        hub.emit_info(st);
    }
}

fn start_run_locked(hub: &Arc<Hub>, s: &Arc<Session>, st: &mut SessionState) {
    // No run starts during shutdown: queued messages stay queued, and the shutdown persist writes
    // them to the transcript.
    if !live(hub, s, st) || queue_submission(hub, s, st) {
        return;
    }
    let cancel = CancellationToken::new();
    let retry_now = Arc::new(Notify::new());
    let id = hub.next_run_id();
    st.last_run_id = Some(id);
    st.run = Some(RunHandle {
        cancel: cancel.clone(),
        retry_now: retry_now.clone(),
        id,
        undo_removed: None,
    });
    st.user_aborted = false;
    st.info.last_error = None;
    st.info.busy_since = Some(now_ms());
    hub.set_status(st, SessionStatus::Busy);
    tokio::spawn(run_task(hub.clone(), s.clone(), cancel, retry_now, id));
}

/// Starts a run for an idle session without adding a new user message (e.g. draining restored
/// queue items or resuming after a cross-restart tool result was recorded).
pub(crate) fn resume_run(hub: &Arc<Hub>, s: &Arc<Session>) {
    let mut st = s.lock();
    start_run_locked(hub, s, &mut st);
}

fn queue_should_restart(st: &SessionState) -> bool {
    let has_redirect = st
        .queue
        .iter()
        .any(|m| matches!(m.source, MessageSource::Human | MessageSource::Spawn { .. }));
    !st.closed && (!st.user_aborted || has_redirect)
}

/// Handoff rollback can race both the original run's exit and a replacement run.
pub(crate) fn resume_restored_run(hub: &Arc<Hub>, s: &Arc<Session>, run_id: u64) {
    let mut st = s.lock();
    if !live(hub, s, &st) || st.last_run_id != Some(run_id) || st.run.is_some() {
        return;
    }
    if st.text_base.conflicted() || !matches!(st.info.status, SessionStatus::Idle) {
        return;
    }
    if st.handoff_queue.is_some() || st.queue.is_empty() || !queue_should_restart(&st) {
        return;
    }
    start_run_locked(hub, s, &mut st);
}

/// Start an arbitrary task as the session's run (used for manual compaction).
pub fn start_custom_run<F, Fut>(hub: &Arc<Hub>, s: &Arc<Session>, f: F) -> Result<(), String>
where
    F: FnOnce(Arc<Hub>, Arc<Session>, CancellationToken) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let mut st = s.lock();
    crate::api::editable(hub, s, &st).map_err(|e| e.message)?;
    if queue_submission(hub, s, &st) {
        return Err("Session is busy.".into());
    }
    let cancel = CancellationToken::new();
    let retry_now = Arc::new(Notify::new());
    let id = hub.next_run_id();
    st.last_run_id = Some(id);
    st.run = Some(RunHandle {
        cancel: cancel.clone(),
        retry_now,
        id,
        undo_removed: None,
    });
    st.user_aborted = false;
    st.info.last_error = None;
    st.info.busy_since = Some(now_ms());
    // `busy_since` is only set while not idle, so the status changes in the same Info.
    hub.set_status(&mut st, SessionStatus::Busy);
    let (hub2, s2) = (hub.clone(), s.clone());
    tokio::spawn(async move {
        let guard = RunGuard::new(hub2.clone(), s2.clone(), id);
        f(hub2, s2, cancel).await;
        guard.finish(false);
    });
    Ok(())
}

/// Immediately wake a session sleeping in `SessionStatus::Retrying` backoff.
pub fn retry_now(s: &Session) -> bool {
    let st = s.lock();
    if !matches!(st.info.status, SessionStatus::Retrying { .. }) {
        return false;
    }
    let Some(r) = &st.run else {
        return false;
    };
    r.retry_now.notify_one();
    true
}

/// Immediately end the pre-execution delay of a delayed tool call and run it now.
pub fn run_tool_now(s: &Session, call_id: Option<&str>) -> bool {
    let mut st = s.lock();
    if st.run.as_ref().is_none_or(|r| r.cancel.is_cancelled()) {
        return false;
    }
    let matches = st
        .pending_delay
        .as_ref()
        .is_some_and(|p| call_id.is_none_or(|id| p.call_id == id));
    if !matches {
        return false;
    }
    st.pending_delay
        .take()
        .is_some_and(|p| p.tx.send(()).is_ok())
}

/// Abort the current run (Esc). Pending permissions resolve as denied.
pub fn abort(hub: &Arc<Hub>, s: &Arc<Session>, by_user: bool) {
    abort_locked(hub, s, &mut s.lock(), by_user);
}

/// Claim the run without unlocking between the caller's final checks and cancellation.
pub(crate) fn abort_for_undo_locked(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    st: &mut SessionState,
    run_id: u64,
) -> Option<Arc<OnceLock<String>>> {
    if crate::api::editable(hub, s, st).is_err()
        || crate::ops::update_held(hub, s, st)
        || !st.queue.is_empty()
    {
        return None;
    }
    let run = st.run.as_mut()?;
    if run.id != run_id || run.cancel.is_cancelled() || run.undo_removed.is_some() {
        return None;
    }
    let receipt = Arc::new(OnceLock::new());
    run.undo_removed = Some(receipt.clone());
    abort_locked(hub, s, st, true);
    Some(receipt)
}

pub(crate) fn abort_locked(hub: &Arc<Hub>, s: &Arc<Session>, st: &mut SessionState, by_user: bool) {
    if let Some(r) = &st.run {
        r.cancel.cancel();
    }
    if by_user {
        st.user_aborted = true;
    }
    st.pending_delay = None;
    let perms: Vec<PendingPerm> = std::mem::take(&mut st.perms);
    for mut p in perms {
        if let Some(tx) = p.tx.take() {
            // A gone receiver means the waiting tool call already ended.
            let _ = tx.send(PermReply {
                allow: false,
                always: false,
            });
        }
        hub.emit(
            &s.id,
            SessionEvent::PermissionResolved {
                call_id: p.request.call_id,
            },
        );
    }
    crate::question::clear(hub, s, st);
}

/// Wait (bounded) until the session has no run.
pub(crate) async fn wait_idle(s: &Arc<Session>, timeout: Duration) -> bool {
    let start = Instant::now();
    while s.lock().run.is_some() {
        if start.elapsed() > timeout {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    true
}

struct RunGuard {
    hub: Arc<Hub>,
    s: Arc<Session>,
    id: u64,
    active: bool,
}

impl RunGuard {
    fn new(hub: Arc<Hub>, s: Arc<Session>, id: u64) -> Self {
        Self {
            hub,
            s,
            id,
            active: true,
        }
    }

    fn finish(mut self, completed: bool) {
        self.active = false;
        finish_run(&self.hub, &self.s, self.id, completed);
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            if std::thread::panicking() {
                tracing::error!(
                    session = %self.s.id,
                    "session run task panicked; forcing idle cleanup"
                );
            }
            finish_run(&self.hub, &self.s, self.id, false);
        }
    }
}

async fn run_task(
    hub: Arc<Hub>,
    s: Arc<Session>,
    cancel: CancellationToken,
    retry_now: Arc<Notify>,
    id: u64,
) {
    let guard = RunGuard::new(hub.clone(), s.clone(), id);
    let outcome = run_loop(&hub, &s, &cancel, &retry_now).await;
    if let Outcome::Aborted = &outcome {
        let deferred = hub.update.deferred_update_tool_for(&s.id);
        let skip = deferred.as_ref().map(|(mid, idx)| (mid.as_str(), *idx));
        let mut st = s.lock();
        let first = st.writable_from().unwrap_or(st.messages.len());
        let tail = &mut st.messages[first..];
        cancel_unfinished(tail, CANCELLED_OUTPUT, skip);
        if let Some(m) = tail.last_mut()
            && m.role == Role::Assistant
            && m.error.is_none()
            && skip.is_none_or(|(mid, _)| m.id != mid)
        {
            m.error = Some(ABORTED_ERROR.into());
            m.time_end.get_or_insert(now_ms());
            hub.emit_message(&s.id, m);
        }
    }
    if let Outcome::Failed(text) = &outcome {
        tracing::warn!(session = %s.id, "turn failed");
        // Keep a visible record of the failure (an assistant message without parts is never
        // sent to the model).
        let (model, agent) = {
            let st = s.lock();
            (st.info.model.clone(), st.info.agent.clone())
        };
        let mut m = new_message(Role::Assistant, MessageSource::Human, vec![]);
        m.time_end = Some(m.time);
        m.model = Some(model);
        m.agent = Some(agent);
        m.error = Some(text.clone());
        let mut st = s.lock();
        hub.emit_message(&s.id, &m);
        st.messages.push(m);
        hub.emit(&s.id, SessionEvent::Error { text: text.clone() });
        st.info.last_error = Some(text.clone());
        if !st.stopped_by_user() {
            hub.notify(&st, NotifyKind::TurnError, Some(text.clone()));
        }
    }
    guard.finish(matches!(outcome, Outcome::Done));
}

/// Ends the run `id`. `completed`: the turn ended normally (the user is told if the session
/// goes idle).
fn finish_run(hub: &Arc<Hub>, s: &Arc<Session>, id: u64, completed: bool) {
    let deferred = hub.update.deferred_update_tool_for(&s.id);
    let skip = deferred.as_ref().map(|(mid, idx)| (mid.as_str(), *idx));
    {
        let mut st = s.lock();
        if st.run.as_ref().map(|r| r.id) != Some(id) {
            return;
        }
        st.run = None;
        if let Some(first) = st.writable_from()
            && cancel_unfinished(&mut st.messages[first..], CANCELLED_OUTPUT, skip)
            && let Some(last) = st.messages.last().filter(|m| m.role == Role::Assistant)
        {
            hub.emit_message(&s.id, last);
        }
        crate::agent_switch::deliver(hub, &mut st);
        let perms: Vec<PendingPerm> = std::mem::take(&mut st.perms);
        for p in perms {
            hub.emit(
                &s.id,
                SessionEvent::PermissionResolved {
                    call_id: p.request.call_id,
                },
            );
        }
        crate::question::clear(hub, s, &mut st);
        st.pending_delay = None;
        st.pending_compact = None;
        if std::mem::take(&mut st.notice_pending) {
            // Aborted / failed before the notice was delivered: allow it again later.
            st.context_notice = false;
        }
        st.info.busy_since = None;
        hub.set_status(&mut st, SessionStatus::Idle);
        let mut restart = false;
        if !st.queue.is_empty() {
            // After a user abort, a prompt the user typed while busy is the redirect they want
            // answered ("type a correction, then interrupt"); peer messages alone do not restart.
            if !queue_should_restart(&st) {
                while let Some(m) = st.queue.pop_front() {
                    hub.emit_message(&s.id, &m);
                    st.push_message(m);
                }
                emit_queue(hub, s, &st);
            } else {
                restart = true;
            }
        }
        hub.emit_info(&st);
        if completed && !restart && !st.stopped_by_user() {
            hub.notify(&st, NotifyKind::TurnDone, None);
        }
        if restart {
            start_run_locked(hub, s, &mut st);
        }
    }
    #[cfg(test)]
    {
        use crate::store::final_probe::{Point, hit};
        hit(&hub.store.path, &s.id, Point::BeforeFinishPersist);
    }
    crate::ops::persist(hub, s);
}

// ---------------------------------------------------------------------------
// Main loop
// ---------------------------------------------------------------------------

async fn run_loop(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    cancel: &CancellationToken,
    retry_now: &Notify,
) -> Outcome {
    loop {
        if cancel.is_cancelled() {
            return Outcome::Aborted;
        }
        drain_queue(hub, s);
        let prep = match prepare(hub, s, cancel).await {
            Ok(p) => p,
            Err(e) => {
                return if cancel.is_cancelled() {
                    Outcome::Aborted
                } else {
                    Outcome::Failed(e)
                };
            }
        };
        // Automatic compaction.
        let (used, auto) = {
            let st = s.lock();
            (st.info.context.used, st.info.context.auto)
        };
        let compactable = crate::compaction::compactable_upto(&s.lock().messages).is_some();
        let should_compact = prep.cfg.compaction.auto && auto > 0 && used >= auto && compactable;
        if should_compact
            && let Err(e) =
                crate::compaction::compact(hub, s, &prep, cancel, ErrorScope::Plain).await
        {
            if cancel.is_cancelled() {
                return Outcome::Aborted;
            }
            hub.emit_from(
                s,
                SessionEvent::Error {
                    text: format!("Automatic compaction failed: {e}"),
                },
            );
        }
        let prep = if s.lock().system.is_none() {
            match prepare(hub, s, cancel).await {
                Ok(p) => p,
                Err(e) => {
                    return if cancel.is_cancelled() {
                        Outcome::Aborted
                    } else {
                        Outcome::Failed(e)
                    };
                }
            }
        } else {
            prep
        };
        crate::goal::inject_for_epoch(hub, s, prep.cfg.images_auto_resize).await;
        let msg_id = match stream_with_retry(hub, s, &prep, cancel, retry_now).await {
            Ok(id) => id,
            Err(o) => return o,
        };
        let has_tools = {
            let st = s.lock();
            st.find_message(&msg_id)
                .map(|i| {
                    st.messages[i]
                        .parts
                        .iter()
                        .any(|p| matches!(p, Part::Tool { .. }))
                })
                .unwrap_or(false)
        };
        if has_tools {
            execute_batch(hub, s, &prep, &msg_id, cancel).await;
            if !cancel.is_cancelled() {
                crate::instructions::inject_after_batch(hub, s, &prep, &msg_id);
            }
            crate::ops::persist(hub, s);
            if cancel.is_cancelled() {
                return Outcome::Aborted;
            }
            apply_pending_compact(hub, s, &prep);
            context_notice(hub, s, &prep);
            continue;
        }
        // Without another request in this run the notice goes out with the next prompt.
        context_notice(hub, s, &prep);
        if !s.lock().queue.is_empty() {
            continue;
        }
        if must_report_reminder(hub, s) {
            continue;
        }
        return Outcome::Done;
    }
}

fn drain_queue(hub: &Arc<Hub>, s: &Arc<Session>) {
    let mut st = s.lock();
    let mut any = false;
    while let Some(m) = st.queue.pop_front() {
        hub.emit_message(&s.id, &m);
        st.push_message(m);
        any = true;
    }
    if any {
        emit_queue(hub, s, &st);
        hub.emit_info(&st);
    }
}

/// Tells frontends what is waiting in the queue now.
pub(crate) fn emit_queue(hub: &Arc<Hub>, s: &Arc<Session>, st: &SessionState) {
    hub.emit(
        &s.id,
        SessionEvent::Queue {
            messages: st.queue.iter().cloned().collect(),
        },
    );
}

fn apply_pending_compact(hub: &Arc<Hub>, s: &Arc<Session>, prep: &Prep) {
    let summary = s.lock().pending_compact.take();
    if let Some(summary) = summary {
        match crate::compaction::insert_summary(hub, s, prep, &summary, None) {
            Ok(()) => crate::ops::persist(hub, s),
            Err(text) => hub.emit_from(s, SessionEvent::Error { text }),
        }
    }
}

/// Text of the one-time recommend-compaction notice.
fn context_notice_text(c: &ref_proto::ContextUsage, has_todo: bool) -> String {
    let pct = if c.max > 0 {
        c.used as f64 * 100.0 / c.max as f64
    } else {
        0.0
    };
    let action = if has_todo {
        "At a good moment (e.g. after finishing the current step), update the todo list first if needed, then call compact_context with a thorough summary to continue with a fresh context."
    } else {
        "At a good moment (e.g. after finishing the current step), call compact_context with a thorough summary to continue with a fresh context."
    };
    format!(
        "[Context notice] This conversation has used {} of {} tokens ({pct:.0}%), past the recommended compaction point ({} tokens). {action}",
        c.used, c.max, c.recommend
    )
}

/// Appends the recommend-compaction notice if it became due (see `finalize_message`).
fn context_notice(hub: &Arc<Hub>, s: &Arc<Session>, prep: &Prep) {
    {
        let mut st = s.lock();
        if !std::mem::take(&mut st.notice_pending) {
            return;
        }
        if !prep
            .tools
            .iter()
            .any(|e| e.def.name == toolset::COMPACT_CONTEXT)
        {
            return;
        }
        let has_todo = prep.tools.iter().any(|e| e.def.name == toolset::TODO);
        let msg = user_message(
            MessageSource::Reminder,
            context_notice_text(&st.info.context, has_todo),
            vec![],
        );
        hub.emit_message(&s.id, &msg);
        st.push_message(msg);
        hub.emit_info(&st);
    }
    crate::ops::persist(hub, s);
}

/// Appends a must_report reminder when needed. Returns true if one was added.
fn must_report_reminder(hub: &Arc<Hub>, s: &Arc<Session>) -> bool {
    let parent = {
        let st = s.lock();
        if !st.info.must_report || st.reported || st.reminders >= MAX_REMINDERS {
            return false;
        }
        match &st.info.parent {
            Some(p) => p.clone(),
            None => return false,
        }
    };
    let Some(ps) = hub.session(&parent) else {
        return false;
    };
    let pname = ps.lock().info.name.clone();
    let text = format!(
        "{REMINDER_PREFIX} You stopped without reporting. Send your result (or what blocks you) to \"{pname}\" with send_message (to: \"{parent}\")."
    );
    let msg = user_message(MessageSource::Reminder, text, vec![]);
    {
        let mut st = s.lock();
        st.reminders += 1;
        hub.emit_message(&s.id, &msg);
        st.push_message(msg);
    }
    crate::ops::persist(hub, s);
    true
}

/// Resolve config, model, system prompt (cached) and tools for the next request.
pub(crate) async fn prepare(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    cancel: &CancellationToken,
) -> Result<Prep, String> {
    let (cfg, agent, cwd, model_ref, cached_system) = {
        let mut st = s.lock();
        // The agent is read here for the request, so a switch made during the run is told now.
        crate::agent_switch::deliver(hub, &mut st);
        (
            st.cfg.clone(),
            st.info.agent.clone(),
            st.info.cwd.clone(),
            st.info.model.clone(),
            st.system.clone(),
        )
    };
    let servers = hub.mcp.servers_for(&cfg);
    for srv in &servers {
        tokio::select! {
            _ = srv.wait_ready(hub.opts.mcp_wait) => {}
            _ = cancel.cancelled() => return Err(ABORTED.into()),
        }
    }
    let tools = toolset::assemble(&cfg, &agent, &servers);
    let system = if let Some(system) = cached_system {
        system
    } else {
        let mcp_instructions: Vec<(String, String)> = servers
            .iter()
            .filter_map(|x| x.instructions().map(|i| (x.name.clone(), i)))
            .collect();
        let home = hub.opts.home.clone();
        let cfg2 = cfg.clone();
        let agent2 = agent.clone();
        let prompt_cwd = cwd.clone();
        let parts = tokio::task::spawn_blocking(move || {
            crate::prompt::build(&crate::prompt::PromptInput {
                cfg: &cfg2,
                agent: &agent2,
                cwd: std::path::Path::new(&prompt_cwd),
                home: home.as_deref(),
                mcp_instructions,
            })
        })
        .await
        .map_err(|e| format!("building the system prompt failed: {e}"))?;
        {
            let mut st = s.lock();
            if Arc::ptr_eq(&st.cfg, &cfg) && st.info.agent == agent && st.info.cwd == cwd {
                st.system = Some(parts.clone());
            }
        }
        parts
    };
    let (provider, model) = crate::models::resolve(&cfg, &model_ref, Some(&agent))?;
    Ok(Prep {
        cfg,
        provider,
        model,
        model_ref,
        agent,
        cwd,
        system,
        tools,
    })
}

/// Recheck the session and the exact configuration used to resolve the recipient
/// after asynchronous preparation, including on retries and after compaction.
pub(crate) fn check_request(
    hub: &Hub,
    s: &Arc<Session>,
    st: &SessionState,
    prep: &Prep,
) -> Result<(), String> {
    if !live(hub, s, st)
        || !Arc::ptr_eq(&st.cfg, &prep.cfg)
        || st.info.agent != prep.agent
        || st.info.model != prep.model_ref
        || st.info.cwd != prep.cwd
    {
        return Err("Session or model configuration changed; please retry.".into());
    }
    Ok(())
}

const READ: &str = "read";

/// With a nonempty host tool list none of the three builders derive tools or choice
/// from messages. Project the same request before resolving any attachment bytes.
fn wire_read_available(p: &Prep, req: &ref_llm::Request) -> bool {
    let mut reads = p.tools.iter().filter(|e| e.def.name == READ);
    if !reads
        .next()
        .is_some_and(|e| matches!(e.kind, Kind::Builtin))
        || reads.next().is_some()
    {
        return false;
    }

    let baseline = Model {
        id: p.model.id.clone(),
        options: Default::default(),
        ..p.model
    };
    let Ok(expected) = ref_llm::build_body(&p.provider, &baseline, req) else {
        return false;
    };
    let Ok(body) = ref_llm::build_body(&p.provider, &p.model, req) else {
        return false;
    };
    permits_read(p.provider.api, &body, &expected)
}

fn tool_name(api: ApiKind, tool: &Value) -> Option<&str> {
    match api {
        ApiKind::OpenAIChat => tool.get("function")?.get("name")?.as_str(),
        ApiKind::OpenAIResponses | ApiKind::Anthropic => tool.get("name")?.as_str(),
    }
}

fn same_definition(api: ApiKind, tool: &Value, host: &Value) -> bool {
    if api != ApiKind::Anthropic {
        return tool == host;
    }
    if let Some(cache) = tool.get("cache_control") {
        let valid = cache["type"] == "ephemeral"
            && cache.get("ttl").is_none_or(|v| v == "5m" || v == "1h")
            && cache
                .as_object()
                .is_some_and(|fields| fields.keys().all(|k| matches!(k.as_str(), "type" | "ttl")));
        if !valid {
            return false;
        }
    }
    let Some(fields) = tool.as_object() else {
        return false;
    };
    ["name", "description", "input_schema"]
        .iter()
        .all(|key| tool.get(*key) == host.get(*key))
        && fields.len() == 3 + usize::from(fields.contains_key("cache_control"))
}

/// Only unambiguous subsets and permutations of the host declarations are proven.
fn declared_tools<'a>(api: ApiKind, body: &'a Value, expected: &Value) -> Option<HashSet<&'a str>> {
    let mut host = HashMap::new();
    for tool in expected.get("tools")?.as_array()? {
        host.insert(tool_name(api, tool)?, tool);
    }
    let mut declared = HashSet::new();
    for tool in body.get("tools")?.as_array()? {
        let name = tool_name(api, tool)?;
        if !declared.insert(name) || !same_definition(api, tool, host.get(name)?) {
            return None;
        }
    }
    Some(declared)
}

fn function_choice(api: ApiKind, choice: &Value) -> Option<&str> {
    if choice["type"] != "function" || choice.as_object()?.len() != 2 {
        return None;
    }
    if api == ApiKind::OpenAIChat && choice.get("function")?.as_object()?.len() != 1 {
        return None;
    }
    tool_name(api, choice)
}

fn openai_choice(api: ApiKind, choice: &Value, declared: &HashSet<&str>) -> bool {
    if matches!(choice.as_str(), Some("auto" | "required")) {
        return true;
    }
    if choice["type"] != "allowed_tools" {
        return function_choice(api, choice) == Some(READ);
    }
    let list = if api == ApiKind::OpenAIChat {
        if choice.as_object().is_none_or(|c| c.len() != 2) {
            return false;
        }
        &choice["allowed_tools"]
    } else {
        choice
    };
    let fields = if api == ApiKind::OpenAIChat { 2 } else { 3 };
    if list.as_object().is_none_or(|l| l.len() != fields)
        || !matches!(list["mode"].as_str(), Some("auto" | "required"))
    {
        return false;
    }
    let Some(tools) = list["tools"].as_array() else {
        return false;
    };
    let mut allowed = HashSet::new();
    for tool in tools {
        let Some(name) = function_choice(api, tool) else {
            return false;
        };
        if !declared.contains(name) || !allowed.insert(name) {
            return false;
        }
    }
    allowed.contains(READ)
}

/// Check the final object, after defaulting, budget fitting and both overlays.
/// Unknown is not disabled: it cannot justify disclosing an attachment path.
fn anthropic_thinking(body: &Value) -> Option<bool> {
    let Some(thinking) = body.get("thinking") else {
        return Some(false);
    };
    let fields = thinking.as_object()?;
    let kind = fields.get("type")?.as_str()?;
    if kind == "disabled" {
        return (fields.len() == 1).then_some(false);
    }
    let limit = body.get("max_tokens")?.as_u64()?;
    if limit == 0 || body.get("temperature").is_some() || body.get("top_p").is_some() {
        return None;
    }
    match kind {
        "enabled" if fields.len() == 2 => {
            let budget = fields.get("budget_tokens")?.as_u64()?;
            (1024 <= budget && budget < limit).then_some(true)
        }
        "adaptive" if fields.len() == 1 => Some(true),
        "adaptive" if fields.len() == 2 && fields.get("display")?.as_str()? == "summarized" => {
            Some(true)
        }
        _ => None,
    }
}

fn anthropic_choice(body: &Value, choice: &Value) -> bool {
    let Some(fields) = choice.as_object() else {
        return false;
    };
    if fields
        .get("disable_parallel_tool_use")
        .is_some_and(|v| !v.is_boolean())
    {
        return false;
    }
    let count = fields.len() - usize::from(fields.contains_key("disable_parallel_tool_use"));
    let Some(thinking) = anthropic_thinking(body) else {
        return false;
    };
    match choice["type"].as_str() {
        Some("auto") => count == 1,
        Some("any") => !thinking && count == 1,
        Some("tool") => !thinking && count == 2 && choice["name"] == READ,
        _ => false,
    }
}

fn permits_read(api: ApiKind, body: &Value, expected: &Value) -> bool {
    let Some(declared) = declared_tools(api, body, expected) else {
        return false;
    };
    if !declared.contains(READ) {
        return false;
    }
    // Don't interpret legacy functions, aliases or unknown filters as default auto.
    let Some(fields) = body.as_object() else {
        return false;
    };
    for (key, value) in fields {
        match key.as_str() {
            "tools" | "tool_choice" => continue,
            "parallel_tool_calls" if api != ApiKind::Anthropic && value.is_boolean() => continue,
            _ => {
                let key = key.to_ascii_lowercase();
                if key.contains("tool") || key.contains("function") {
                    return false;
                }
            }
        }
    }
    let Some(choice) = body.get("tool_choice") else {
        return api == ApiKind::OpenAIChat;
    };
    match api {
        ApiKind::OpenAIChat | ApiKind::OpenAIResponses => openai_choice(api, choice, &declared),
        ApiKind::Anthropic => anthropic_choice(body, choice),
    }
}

/// The single encrypted-reasoning selector must be ignored or already implicit.
fn plain_include(api: ApiKind, model: &Model, value: &Value) -> bool {
    let Some([item]) = value.as_array().map(Vec::as_slice) else {
        return false;
    };
    if item != "reasoning.encrypted_content" {
        return false;
    }
    match api {
        ApiKind::OpenAIChat | ApiKind::Anthropic => return true,
        ApiKind::OpenAIResponses => {}
    }
    let opts = &model.options;
    if opts
        .get("store")
        .is_some_and(|v| v.as_bool() != Some(false))
    {
        return false;
    }
    // Match Responses' first-present, trimmed option lookup. Never use one
    // spelling to justify the exemption when the other contradicts it.
    let alias = |camel: &str, snake: &str| {
        let first = opts.get(camel);
        let second = opts.get(snake);
        if first.zip(second).is_some_and(|(a, b)| a != b) {
            return None;
        }
        let name = first
            .or(second)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Some(name)
    };
    let Some(effort) = alias("reasoningEffort", "reasoning_effort") else {
        return false;
    };
    let Some(summary) = alias("reasoningSummary", "reasoning_summary") else {
        return false;
    };
    (model.reasoning || effort.is_some() || summary.is_some()) && effort != Some("none")
}

fn plain_temperature(provider: &Provider, model: &Model, value: &Value) -> bool {
    let opts = &model.options;
    if opts.get("temperature").is_some_and(|v| v != value)
        || model
            .temperature
            .map(Value::from)
            .as_ref()
            .is_some_and(|v| v != value)
    {
        return false;
    }
    match provider.api {
        // Both forward the same top-level options.temperature scalar verbatim.
        ApiKind::OpenAIChat | ApiKind::OpenAIResponses => return true,
        ApiKind::Anthropic => {}
    }
    if ["thinking", "effort", "reasoningEffort", "reasoning_effort"]
        .iter()
        .any(|key| opts.contains_key(*key))
    {
        return false;
    }
    // Anthropic only forwards Model.temperature, and may suppress it based on
    // model id. Probe that scalar alone, never real input or arbitrary options.
    let canonical = Model {
        id: model.id.clone(),
        options: Default::default(),
        temperature: value.as_f64(),
        ..*model
    };
    let shell = ref_llm::Request {
        system: vec![],
        messages: vec![],
        tools: vec![],
        session_id: String::new(),
    };
    ref_llm::build_body(provider, &canonical, &shell)
        .is_ok_and(|body| body.get("temperature") == Some(value))
}

/// Unknown extensions may replace or augment message input. Check both overlays
/// independently: a later override cannot make an opaque source trustworthy.
fn plain_options(provider: &Provider, model: &Model) -> bool {
    let mut temperature: Option<&Value> = None;
    let known = model.options.iter().all(|(key, value)| match key.as_str() {
        "include" => plain_include(provider.api, model, value),
        "body" | "extraBody" => {
            let Some(fields) = value.as_object().filter(|fields| fields.len() == 1) else {
                return false;
            };
            let Some(t) = fields.get("temperature") else {
                return false;
            };
            if !t.as_f64().is_some_and(f64::is_finite) || temperature.is_some_and(|v| v != t) {
                return false;
            }
            temperature = Some(t);
            true
        }
        "temperature"
        | "topP"
        | "top_p"
        | "topK"
        | "top_k"
        | "max_tokens"
        | "max_output_tokens"
        | "max_completion_tokens"
        | "seed" => value.is_number(),
        "store"
        | "parallelToolCalls"
        | "parallel_tool_calls"
        | "disableParallelToolUse"
        | "setCacheKey"
        | "strictJsonSchema" => value.is_boolean(),
        "reasoningEffort" | "reasoning_effort" | "reasoningSummary" | "reasoning_summary"
        | "effort" | "textVerbosity" | "serviceTier" | "service_tier" | "promptCacheKey"
        | "prompt_cache_key" | "safetyIdentifier" => value.is_string(),
        "thinking" => value.as_object().is_some_and(|fields| {
            fields.iter().all(|(key, v)| match key.as_str() {
                "type" | "display" => v.is_string(),
                "budget_tokens" | "budgetTokens" => v.is_number(),
                _ => false,
            })
        }),
        _ => false,
    });
    known && temperature.is_none_or(|t| plain_temperature(provider, model, t))
}

pub(crate) fn option_scope(provider: &Provider, model: &Model) -> ErrorScope {
    if plain_options(provider, model) {
        ErrorScope::Plain
    } else {
        ErrorScope::Protected
    }
}

pub(crate) fn snapshot_scope(st: &SessionState, options: ErrorScope) -> ErrorScope {
    if st.window_start_seq > 0 {
        ErrorScope::Protected
    } else {
        options
    }
}

fn request_scope(st: &SessionState, options: ErrorScope, draft: &ChatDraft) -> ErrorScope {
    snapshot_scope(st, options).join(draft.scope)
}

async fn build_request(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    prep: &Prep,
) -> Result<(ref_llm::Request, ErrorScope), String> {
    let mut req = ref_llm::Request {
        system: prep.system.clone(),
        messages: vec![],
        tools: prep.tools.iter().map(|e| e.def.clone()).collect(),
        session_id: s.id.clone(),
    };
    let options = option_scope(&prep.provider, &prep.model);
    let (draft, scope) = {
        let st = s.lock();
        let draft = draft(&st.messages, prep.model.images);
        let scope = request_scope(&st, options, &draft);
        (draft, scope)
    };
    let show_paths = !draft.slots.is_empty()
        && !hub.opts.is_mock
        && hub.opts.sandbox_cwd.is_none()
        && wire_read_available(prep, &req);
    req.messages = crate::images::prepare_attachments(
        hub.store.clone(),
        draft,
        prep.cfg.clone(),
        show_paths.then(|| prep.agent.clone()),
    )
    .await?;
    Ok((req, scope))
}

// ---------------------------------------------------------------------------
// Streaming + retry
// ---------------------------------------------------------------------------

const DEFAULT_RETRY_MAX_DELAY_SECS: u64 = 600;

/// Longest wait between retries: the configured `retry_max_delay`, or the default when it is 0.
pub(crate) fn retry_max_delay(cfg: &Config) -> Duration {
    match cfg.retry_max_delay {
        0 => Duration::from_secs(DEFAULT_RETRY_MAX_DELAY_SECS),
        secs => Duration::from_secs(secs),
    }
}

/// Server-provided retry hint filtered by `cfg`'s `retry.*` toggles in strict
/// `header > body_field > text` precedence.
pub(crate) fn effective_retry_after(cfg: &Config, hints: &ref_llm::RetryHints) -> Option<Duration> {
    cfg.retry_respect_headers
        .then_some(hints.header)
        .flatten()
        .or_else(|| {
            cfg.retry_respect_body_fields
                .then_some(hints.body_field)
                .flatten()
        })
        .or_else(|| cfg.retry_parse_error_text.then_some(hints.text).flatten())
}

/// Backoff delay before retry `attempt` (1-based): `base * 2^(attempt-1)` capped at `max`,
/// with `jitter` (within `JITTER_FRACTION` of zero) applied, at least `retry_after`, never above `max`.
pub fn backoff(
    base: Duration,
    attempt: u32,
    max: Duration,
    retry_after: Option<Duration>,
    jitter: f64,
) -> Duration {
    let exp = 2f64.powi(attempt.saturating_sub(1).min(MAX_BACKOFF_EXPONENT) as i32);
    let raw = (base.as_secs_f64() * exp).min(max.as_secs_f64());
    let jittered = raw * (1.0 + jitter.clamp(-JITTER_FRACTION, JITTER_FRACTION));
    let d = Duration::from_secs_f64(jittered);
    let d = match retry_after {
        Some(r) if r > d => r,
        _ => d,
    };
    d.min(max)
}

pub(crate) fn log_reason(e: &LlmError) -> String {
    if e.context_overflow {
        "Model context limit exceeded".into()
    } else if let Some(status) = e.status {
        format!("HTTP {status}: model request failed")
    } else {
        "Model request failed".into()
    }
}

/// Consume only after cancellation and image-limit learning. Classification and
/// retry hints have already been extracted and must survive redaction.
pub(crate) fn public_error(mut e: LlmError, scope: ErrorScope) -> LlmError {
    if matches!(scope, ErrorScope::Protected) {
        e.message = log_reason(&e);
    }
    e
}

/// Streams one assistant message, retrying failures. Returns the finished message id.
async fn stream_with_retry(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    prep: &Prep,
    cancel: &CancellationToken,
    retry_now: &Notify,
) -> Result<String, Outcome> {
    let mut attempt: u32 = 0;
    let mut overflow_compacted = false;
    let max = retry_max_delay(&prep.cfg);
    let mut prep_owned: Option<Prep> = None;
    let mut scope = ErrorScope::Plain;
    loop {
        let p = prep_owned.as_ref().unwrap_or(prep);
        let req = build_request(hub, s, p).await;
        if cancel.is_cancelled() {
            return Err(Outcome::Aborted);
        }
        let (req, source) = req.map_err(Outcome::Failed)?;
        scope = scope.join(source);
        let req = crate::images::clamp_request(req, &p.provider, &p.model).await;
        let mut m = new_message(Role::Assistant, MessageSource::Human, vec![]);
        m.model = Some(p.model_ref.clone());
        m.agent = Some(p.agent.clone());
        let msg_id = m.id.clone();
        {
            let mut st = s.lock();
            if cancel.is_cancelled() {
                return Err(Outcome::Aborted);
            }
            check_request(hub, s, &st, p).map_err(Outcome::Failed)?;
            hub.emit_message(&s.id, &m);
            st.messages.push(m);
            hub.set_status(&mut st, SessionStatus::Busy);
        }
        let mut streamer = Streamer::new(hub.clone(), s.clone(), msg_id.clone());
        let mut on_event = |ev: StreamEvent| streamer.handle(ev);
        let res = ref_llm::stream(&p.provider, &p.model, &req, cancel, &mut on_event).await;
        match res {
            Ok(resp) => {
                finalize_message(hub, s, &msg_id, resp, scope);
                crate::ops::persist(hub, s);
                return Ok(msg_id);
            }
            Err(raw) => {
                if raw.cancelled || cancel.is_cancelled() {
                    keep_aborted_partial(hub, s, &msg_id);
                    return Err(Outcome::Aborted);
                }
                remove_message(hub, s, &msg_id);
                // The provider stated a stricter image limit: the next request is clamped to it.
                if crate::images::learn(&p.provider, &p.model, &raw.message) {
                    continue;
                }
                let e = public_error(raw, scope);
                if e.context_overflow {
                    let np = recover_from_overflow(
                        hub,
                        s,
                        p,
                        cancel,
                        &mut overflow_compacted,
                        &e,
                        scope,
                    )
                    .await?;
                    prep_owned = Some(np);
                    continue;
                }
                if !e.retryable {
                    return Err(Outcome::Failed(e.message));
                }
                attempt += 1;
                if let Some(limit) = hub.opts.retry_limit
                    && attempt >= limit
                {
                    return Err(Outcome::Failed(e.message));
                }
                let jitter = rand::random_range(-JITTER_FRACTION..=JITTER_FRACTION);
                let retry_after = effective_retry_after(&p.cfg, &e.retry_hints);
                let delay = backoff(hub.opts.retry_base, attempt, max, retry_after, jitter);
                tracing::warn!(session = %s.id, attempt, reason = %log_reason(&e), ?delay, "retrying LLM request");
                {
                    let mut st = s.lock();
                    let status = SessionStatus::Retrying {
                        attempt,
                        next_at: now_ms() + delay.as_millis() as i64,
                        error: short_error(&e),
                    };
                    hub.set_status(&mut st, status);
                }
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = retry_now.notified() => {}
                    _ = cancel.cancelled() => return Err(Outcome::Aborted),
                }
            }
        }
    }
}

/// The context overflowed: compacts (once per request) and prepares the request again.
async fn recover_from_overflow(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    p: &Prep,
    cancel: &CancellationToken,
    overflow_compacted: &mut bool,
    e: &LlmError,
    scope: ErrorScope,
) -> Result<Prep, Outcome> {
    if *overflow_compacted {
        return Err(Outcome::Failed(format!(
            "The conversation exceeds the model's context window even after compaction: {}",
            e.message
        )));
    }
    *overflow_compacted = true;
    if let Err(ce) = crate::compaction::compact(hub, s, p, cancel, scope).await {
        if cancel.is_cancelled() {
            return Err(Outcome::Aborted);
        }
        return Err(Outcome::Failed(format!(
            "Context window exceeded ({}) and compaction failed: {ce}",
            e.message
        )));
    }
    prepare(hub, s, cancel).await.map_err(Outcome::Failed)
}

fn short_error(e: &LlmError) -> String {
    crate::util::truncate_chars(e.message.trim(), SHORT_ERROR_CHARS)
}

fn writable_assistant(st: &SessionState, id: &str) -> Option<usize> {
    let i = st.find_message(id)?;
    (i >= st.writable_from()? && st.messages[i].role == Role::Assistant).then_some(i)
}

fn remove_message(hub: &Arc<Hub>, s: &Arc<Session>, id: &str) {
    let mut st = s.lock();
    if let Some(i) = writable_assistant(&st, id) {
        st.messages.remove(i);
        hub.emit(
            &s.id,
            SessionEvent::Removed {
                message_id: id.to_string(),
            },
        );
    }
}

/// On abort mid-stream: keep partial text/reasoning (marked "Aborted"), drop unfinished tool calls.
fn keep_aborted_partial(hub: &Arc<Hub>, s: &Arc<Session>, id: &str) {
    let mut st = s.lock();
    let Some(i) = writable_assistant(&st, id) else {
        return;
    };
    let m = &mut st.messages[i];
    m.parts.retain(|p| match p {
        Part::Tool { .. } => false,
        Part::Text { text, .. } => !text.is_empty(),
        _ => true,
    });
    if m.parts.is_empty() {
        let removed = st.messages.remove(i);
        if i == st.messages.len()
            && let Some(run) = &st.run
            && run.cancel.is_cancelled()
            && let Some(receipt) = &run.undo_removed
        {
            receipt.get_or_init(|| removed.id);
        }
        hub.emit(
            &s.id,
            SessionEvent::Removed {
                message_id: id.to_string(),
            },
        );
        return;
    }
    m.time_end = Some(now_ms());
    m.error = Some(ABORTED_ERROR.into());
    for p in &mut m.parts {
        if let Part::Reasoning { time_end, .. } = p
            && time_end.is_none()
        {
            *time_end = Some(now_ms());
        }
    }
    hub.emit_message(&s.id, m);
}

fn finalize_message(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    id: &str,
    resp: ref_llm::Response,
    scope: ErrorScope,
) {
    let mut st = s.lock();
    let Some(i) = writable_assistant(&st, id) else {
        return;
    };
    let now = now_ms();
    {
        let m = &mut st.messages[i];
        // Reconcile streamed parts with the assembled response (provider data, final args).
        for (bi, block) in resp.blocks.iter().enumerate() {
            match (m.parts.get_mut(bi), block) {
                (Some(Part::Text { text, .. }), AssistantBlock::Text(t)) => *text = t.clone(),
                (
                    Some(Part::Reasoning {
                        text,
                        provider_data,
                        time_end,
                        ..
                    }),
                    AssistantBlock::Reasoning {
                        text: t,
                        provider_data: pd,
                    },
                ) => {
                    *text = t.clone();
                    *provider_data = pd.clone();
                    time_end.get_or_insert(now);
                }
                (
                    Some(Part::Tool {
                        raw_input,
                        provider_data,
                        input,
                        purpose,
                        call_id,
                        ..
                    }),
                    AssistantBlock::ToolCall {
                        arguments,
                        provider_data: pd,
                        id,
                        ..
                    },
                ) => {
                    *raw_input = arguments.clone();
                    *provider_data = pd.clone();
                    *call_id = id.clone();
                    apply_parsed_input(arguments, input, purpose);
                }
                (None, b) => m.parts.push(block_to_part(b, now)),
                _ => {}
            }
        }
        m.time_end = Some(now);
        m.usage = Some(resp.usage);
        match resp.stop_reason.as_str() {
            STOP_END | STOP_TOOL_CALLS | STOP_END_TURN => {}
            STOP_LENGTH => {
                if !m.parts.iter().any(|p| matches!(p, Part::Tool { .. })) {
                    m.error = Some("The response hit the output token limit.".into());
                }
            }
            other if other != "content_filter" && matches!(scope, ErrorScope::Protected) => {
                m.error = Some("Response ended unexpectedly.".into());
            }
            other => m.error = Some(format!("Response ended: {other}")),
        }
    }
    hub.emit_message(&s.id, &st.messages[i]);
    let mut ctx = crate::models::context_for(&st.cfg, &st.info.model);
    ctx.used = resp.usage.total_context();
    st.info.context = ctx;
    // First time per context epoch past the recommended point: notify the model at the next
    // safe point (after the current tool batch).
    // Skipped when automatic compaction is about to run anyway.
    let auto_due = st.cfg.compaction.auto && ctx.auto > 0 && ctx.used >= ctx.auto;
    let recommend_due = ctx.recommend > 0 && ctx.used >= ctx.recommend;
    if !st.context_notice && !auto_due && recommend_due {
        st.context_notice = true;
        st.notice_pending = true;
    }
    st.info.updated_at = now;
    hub.emit_info(&st);
}

/// Sets `input` and `purpose` from raw tool arguments. Malformed arguments leave them as they
/// are: the call reports the parse error when it executes (see `run_one`).
fn apply_parsed_input(raw: &str, input: &mut Value, purpose: &mut String) {
    if let Ok((v, p)) = parse_tool_input(raw) {
        *input = v;
        *purpose = p;
    }
}

fn block_to_part(b: &AssistantBlock, now: i64) -> Part {
    match b {
        AssistantBlock::Text(t) => Part::Text {
            text: t.clone(),
            time: now,
        },
        AssistantBlock::Reasoning {
            text,
            provider_data,
        } => Part::Reasoning {
            text: text.clone(),
            time: now,
            time_end: Some(now),
            provider_data: provider_data.clone(),
        },
        AssistantBlock::ToolCall {
            id,
            name,
            arguments,
            provider_data,
        } => {
            let mut input = Value::Null;
            let mut purpose = String::new();
            apply_parsed_input(arguments, &mut input, &mut purpose);
            tool_part(
                id.clone(),
                name.clone(),
                purpose,
                input,
                arguments.clone(),
                provider_data.clone(),
                now,
            )
        }
    }
}

fn tool_part(
    call_id: String,
    name: String,
    purpose: String,
    input: Value,
    raw_input: String,
    provider_data: Option<Value>,
    now: i64,
) -> Part {
    Part::Tool {
        call_id,
        name,
        purpose,
        input,
        raw_input,
        state: ToolState::Streaming,
        output: None,
        meta: None,
        images: vec![],
        time: now,
        time_end: None,
        run_at: None,
        provider_data,
    }
}

/// Applies stream events to the in-progress assistant message (synchronously, short locks).
struct Streamer {
    hub: Arc<Hub>,
    s: Arc<Session>,
    msg_id: String,
}

impl Streamer {
    fn new(hub: Arc<Hub>, s: Arc<Session>, msg_id: String) -> Streamer {
        Streamer { hub, s, msg_id }
    }

    fn handle(&mut self, ev: StreamEvent) {
        let mut st = self.s.lock();
        let Some(mi) = st.find_message(&self.msg_id) else {
            return;
        };
        let now = now_ms();
        let sid = self.s.id.clone();
        let msg = &mut st.messages[mi];
        match ev {
            StreamEvent::BlockStart { index, kind } => {
                let part = match kind {
                    BlockKind::Text => Part::Text {
                        text: String::new(),
                        time: now,
                    },
                    BlockKind::Reasoning => Part::Reasoning {
                        text: String::new(),
                        time: now,
                        time_end: None,
                        provider_data: None,
                    },
                    BlockKind::ToolCall { id, name } => tool_part(
                        id,
                        name,
                        String::new(),
                        Value::Null,
                        String::new(),
                        None,
                        now,
                    ),
                };
                // Block indices are sequential; pad defensively.
                while msg.parts.len() < index {
                    msg.parts.push(Part::Text {
                        text: String::new(),
                        time: now,
                    });
                }
                if index < msg.parts.len() {
                    msg.parts[index] = part.clone();
                } else {
                    msg.parts.push(part.clone());
                }
                self.hub.emit(
                    &sid,
                    SessionEvent::Part {
                        message_id: self.msg_id.clone(),
                        index,
                        part,
                    },
                );
            }
            StreamEvent::Delta { index, text } => {
                let Some(part) = msg.parts.get_mut(index) else {
                    return;
                };
                let delta = match part {
                    Part::Text { text: t, .. } => {
                        t.push_str(&text);
                        Delta::Text { text }
                    }
                    Part::Reasoning { text: t, .. } => {
                        t.push_str(&text);
                        Delta::Reasoning { text }
                    }
                    Part::Tool {
                        raw_input, purpose, ..
                    } => {
                        raw_input.push_str(&text);
                        if purpose.is_empty()
                            && let Some(p) = partial_purpose(raw_input)
                        {
                            *purpose = p;
                            let part = part.clone();
                            self.hub.emit(
                                &sid,
                                SessionEvent::Part {
                                    message_id: self.msg_id.clone(),
                                    index,
                                    part,
                                },
                            );
                            return;
                        }
                        Delta::ToolInput { text }
                    }
                    Part::Image { .. } => return,
                };
                self.hub.emit(
                    &sid,
                    SessionEvent::Delta {
                        message_id: self.msg_id.clone(),
                        index,
                        delta,
                    },
                );
            }
            StreamEvent::BlockEnd { index } => {
                let Some(part) = msg.parts.get_mut(index) else {
                    return;
                };
                match part {
                    Part::Reasoning { time_end, .. } => *time_end = Some(now),
                    Part::Tool {
                        raw_input,
                        input,
                        purpose,
                        ..
                    } => {
                        apply_parsed_input(raw_input, input, purpose);
                    }
                    _ => {}
                }
                let part = part.clone();
                self.hub.emit(
                    &sid,
                    SessionEvent::Part {
                        message_id: self.msg_id.clone(),
                        index,
                        part,
                    },
                );
            }
            StreamEvent::Usage(u) => msg.usage = Some(u),
        }
    }
}

// ---------------------------------------------------------------------------
// Tool execution
// ---------------------------------------------------------------------------

struct Call {
    index: usize,
    call_id: String,
    name: String,
    raw: String,
}

/// Update a tool part in place and broadcast it.
fn update_tool(hub: &Hub, s: &Session, msg_id: &str, index: usize, f: impl FnOnce(&mut Part)) {
    let mut st = s.lock();
    if st.closed || !crate::ops::registered(hub, s) {
        return;
    }
    let Some(mi) = writable_assistant(&st, msg_id) else {
        return;
    };
    let Some(part @ Part::Tool { .. }) = st.messages[mi].parts.get_mut(index) else {
        return;
    };
    f(part);
    let part = part.clone();
    hub.emit(
        &s.id,
        SessionEvent::Part {
            message_id: msg_id.to_string(),
            index,
            part,
        },
    );
}

pub(crate) fn set_state(
    hub: &Hub,
    s: &Session,
    msg_id: &str,
    index: usize,
    new: ToolState,
    run_at: Option<i64>,
) {
    update_tool(hub, s, msg_id, index, |p| {
        if let Part::Tool {
            state,
            run_at: ra,
            time,
            ..
        } = p
        {
            *state = new;
            *ra = run_at;
            // Durations shown to the user measure execution only, not approval/delay waits.
            if new == ToolState::Running {
                *time = now_ms();
            }
        }
    });
}

pub(crate) fn finish_tool(
    hub: &Hub,
    s: &Session,
    msg_id: &str,
    index: usize,
    new: ToolState,
    out: ref_tools::ToolOutput,
) {
    update_tool(hub, s, msg_id, index, |p| finish_tool_part(p, new, out));
}

pub(crate) fn finish_tool_part(p: &mut Part, new: ToolState, out: ref_tools::ToolOutput) {
    if let Part::Tool {
        state,
        output,
        meta,
        images,
        time_end,
        run_at,
        ..
    } = p
    {
        *state = new;
        *output = Some(out.text);
        *meta = match (meta.take(), out.meta) {
            (_, Some(m)) => Some(m),
            (Some(Value::Object(mut old)), None) => {
                old.remove(LIVE_OUTPUT_KEY);
                if old.is_empty() {
                    None
                } else {
                    Some(Value::Object(old))
                }
            }
            (old, None) => old,
        };
        *images = out.images;
        *time_end = Some(now_ms());
        *run_at = None;
    }
}

async fn execute_batch(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    prep: &Prep,
    msg_id: &str,
    cancel: &CancellationToken,
) {
    let calls: Vec<Call> = {
        let st = s.lock();
        let Some(mi) = writable_assistant(&st, msg_id) else {
            return;
        };
        st.messages[mi]
            .parts
            .iter()
            .enumerate()
            .filter_map(|(index, p)| match p {
                Part::Tool {
                    call_id,
                    name,
                    raw_input,
                    state,
                    ..
                } if !state.is_final() => Some(Call {
                    index,
                    call_id: call_id.clone(),
                    name: name.clone(),
                    raw: raw_input.clone(),
                }),
                _ => None,
            })
            .collect()
    };
    for call in calls {
        if cancel.is_cancelled() {
            return;
        }
        run_one(hub, s, prep, msg_id, call, cancel).await;
    }
}

/// One tool call of a batch with what its steps need.
struct CallCtx<'a> {
    hub: &'a Arc<Hub>,
    s: &'a Arc<Session>,
    msg_id: &'a str,
    call: &'a Call,
    cancel: &'a CancellationToken,
}

impl CallCtx<'_> {
    /// Ends the call with `state` and `out`.
    fn finish(&self, state: ToolState, out: ref_tools::ToolOutput) {
        finish_tool(self.hub, self.s, self.msg_id, self.call.index, state, out);
    }

    /// Ends the call as cancelled by the user.
    fn finish_cancelled(&self) {
        let out = ref_tools::ToolOutput::err(CANCELLED_OUTPUT);
        self.finish(ToolState::Cancelled, out);
    }

    fn set_state(&self, new: ToolState, run_at: Option<i64>) {
        set_state(self.hub, self.s, self.msg_id, self.call.index, new, run_at);
    }

    /// Applies the permission rules and asks the user when needed. Returns false when the
    /// call was refused (it is finished then).
    async fn authorize(&self, prep: &Prep, entry: &Entry, input: &Value, purpose: &str) -> bool {
        let call = self.call;
        let subject = toolset::subject(&call.name, input);
        let mut action = prep.cfg.permission_for(&prep.agent, &call.name, &subject);
        if action == Action::Ask && self.s.lock().always.contains(&call.name) {
            action = Action::Allow;
        }
        match action {
            Action::Allow => true,
            Action::Deny => {
                let out = ref_tools::ToolOutput::err(format!(
                    "Permission denied by configuration for tool {}.",
                    call.name
                ));
                self.finish(ToolState::Denied, out);
                false
            }
            Action::Ask => self.ask_user(entry, input, purpose).await,
        }
    }

    /// Asks the user for permission and waits for the answer. Returns false when the call
    /// was denied or cancelled (it is finished then).
    async fn ask_user(&self, entry: &Entry, input: &Value, purpose: &str) -> bool {
        let (hub, s, call) = (self.hub, self.s, self.call);
        let preview = if matches!(entry.kind, Kind::Builtin)
            && matches!(call.name.as_str(), "edit" | "write")
        {
            toolset::preview(s, &call.name, input, self.cancel).await
        } else {
            None
        };
        if self.cancel.is_cancelled() {
            self.finish_cancelled();
            return false;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        {
            let mut st = s.lock();
            let request = PermissionRequest {
                session_id: s.id.clone(),
                message_id: self.msg_id.to_string(),
                call_id: call.call_id.clone(),
                tool: call.name.clone(),
                purpose: purpose.to_string(),
                input: input.clone(),
                time: now_ms(),
                preview,
            };
            st.perms.push(PendingPerm {
                request: request.clone(),
                tx: Some(tx),
            });
            hub.set_status(&mut st, SessionStatus::WaitingPermission);
            hub.emit(&s.id, SessionEvent::Permission { request });
            hub.notify(&st, NotifyKind::Permission, Some(call.name.clone()));
        }
        self.set_state(ToolState::AwaitingPermission, None);
        let reply = tokio::select! {
            r = rx => r.ok(),
            _ = self.cancel.cancelled() => None,
        };
        {
            let mut st = s.lock();
            st.perms.retain(|p| p.request.call_id != call.call_id);
            hub.emit(
                &s.id,
                SessionEvent::PermissionResolved {
                    call_id: call.call_id.clone(),
                },
            );
            if let Some(PermReply {
                allow: true,
                always: true,
            }) = reply
            {
                st.always.insert(call.name.clone());
            }
        }
        if let Some(PermReply { allow: true, .. }) = reply {
            // Allowed: the tool may still wait out a delay, but the session no longer waits
            // for the user.
            let mut st = s.lock();
            hub.set_status(&mut st, SessionStatus::Running);
            return true;
        }
        if self.cancel.is_cancelled() {
            self.finish_cancelled();
            return false;
        }
        let out = ref_tools::ToolOutput::err("The user denied this tool call.");
        self.finish(ToolState::Denied, out);
        false
    }

    /// Waits out the configured pre-execution delay. Returns false when cancelled meanwhile
    /// (the call is finished then).
    async fn wait_delay(&self, prep: &Prep) -> bool {
        let delay = prep.cfg.delay_for(&prep.agent, &self.call.name);
        if !(delay > 0.0 && delay.is_finite()) {
            return true;
        }
        let d = Duration::from_secs_f64(delay.min(MAX_TOOL_DELAY_SECS));
        let (tx, rx) = oneshot::channel();
        {
            let mut st = self.s.lock();
            st.pending_delay = Some(PendingDelay {
                call_id: self.call.call_id.clone(),
                tx,
            });
        }
        struct DelayGuard<'a> {
            s: &'a Session,
            call_id: &'a str,
        }
        impl Drop for DelayGuard<'_> {
            fn drop(&mut self) {
                let mut st = self.s.lock();
                if st
                    .pending_delay
                    .as_ref()
                    .is_some_and(|p| p.call_id == self.call_id)
                {
                    st.pending_delay = None;
                }
            }
        }
        let _guard = DelayGuard {
            s: self.s,
            call_id: &self.call.call_id,
        };
        self.set_state(ToolState::Delayed, Some(now_ms() + d.as_millis() as i64));
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => {
                self.finish_cancelled();
                false
            }
            _ = tokio::time::sleep(d) => {
                if self.cancel.is_cancelled() {
                    self.finish_cancelled();
                    false
                } else {
                    true
                }
            }
            res = rx => {
                if self.cancel.is_cancelled() || res.is_err() {
                    self.finish_cancelled();
                    false
                } else {
                    true
                }
            }
        }
    }

    /// Runs the tool and ends the call with its result.
    async fn execute(&self, entry: &Entry, input: Value) {
        let (hub, s, call) = (self.hub, self.s, self.call);
        {
            let mut st = s.lock();
            hub.set_status(&mut st, SessionStatus::Running);
        }
        self.set_state(ToolState::Running, None);
        let tool_cancel = self.cancel.child_token();
        let call_ref = ToolCallRef {
            message_id: self.msg_id.to_string(),
            call_id: call.call_id.clone(),
            part_index: call.index,
        };
        let on_output = live_output_sink(
            hub,
            s,
            &call_ref,
            matches!(entry.kind, Kind::Builtin | Kind::Harness),
        );
        let mut handle = tokio::spawn(toolset::dispatch(
            hub.clone(),
            s.clone(),
            entry.kind.clone(),
            call.name.clone(),
            input,
            tool_cancel.clone(),
            on_output,
            Some(call_ref),
        ));
        let res = tokio::select! {
            r = &mut handle => r,
            _ = self.cancel.cancelled() => {
                match tokio::time::timeout(TOOL_CANCEL_GRACE, &mut handle).await {
                    Ok(r) => r,
                    Err(_) => { handle.abort(); Ok(ref_tools::ToolOutput::err(CANCELLED_OUTPUT)) }
                }
            }
        };
        if self.cancel.is_cancelled()
            && hub
                .update
                .is_deferred_update_tool(&s.id, self.msg_id, self.call.index)
        {
            return;
        }
        let (state, out) = match res {
            _ if self.cancel.is_cancelled() => {
                let mut o = res.unwrap_or_else(|_| ref_tools::ToolOutput::err(CANCELLED_OUTPUT));
                if o.text.trim().is_empty() {
                    o.text = CANCELLED_OUTPUT.into();
                } else if o.text != CANCELLED_OUTPUT {
                    o.text = format!("{}\n\n{CANCELLED_OUTPUT}", o.text);
                }
                (ToolState::Cancelled, o)
            }
            Ok(o) if o.is_error => (ToolState::Error, o),
            Ok(o) => (ToolState::Done, o),
            Err(e) => (
                ToolState::Error,
                ref_tools::ToolOutput::err(format!("Tool crashed: {e}")),
            ),
        };
        self.finish(state, out);
        if !self.cancel.is_cancelled() {
            let mut st = s.lock();
            hub.set_status(&mut st, SessionStatus::Busy);
        }
    }
}

async fn run_one(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    prep: &Prep,
    msg_id: &str,
    call: Call,
    cancel: &CancellationToken,
) {
    let ctx = CallCtx {
        hub,
        s,
        msg_id,
        call: &call,
        cancel,
    };
    let (input, purpose) = match parse_tool_input(&call.raw) {
        Ok(x) => x,
        Err(e) => {
            let raw = crate::util::truncate_chars(&call.raw, MAX_RAW_ARGS_IN_ERROR);
            let out =
                ref_tools::ToolOutput::err(format!("Invalid JSON arguments: {e}; raw: {raw}"));
            ctx.finish(ToolState::Error, out);
            return;
        }
    };
    let Some(entry) = prep.tools.iter().find(|e| e.def.name == call.name) else {
        let out = ref_tools::ToolOutput::err(format!("Unknown tool: {}", call.name));
        ctx.finish(ToolState::Error, out);
        return;
    };
    if !ctx.authorize(prep, entry, &input, &purpose).await {
        return;
    }
    if !ctx.wait_delay(prep).await {
        return;
    }
    // The question tool waits for the user instead of running.
    if call.name == crate::question::TOOL && matches!(entry.kind, Kind::Harness) {
        crate::question::run(hub, s, msg_id, call.index, &call.call_id, &input, cancel).await;
        return;
    }
    ctx.execute(entry, input).await;
}

/// Throttled live output (bash): updates the part's `meta.live_output` with the output tail.
fn live_output_sink(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    call_ref: &ToolCallRef,
    enabled: bool,
) -> toolset::OutputSink {
    if !enabled {
        return None;
    }
    let buf = Arc::new(Mutex::new((
        String::new(),
        // As if the last update was a full interval ago: the first chunk goes out at once.
        Instant::now() - LIVE_OUTPUT_INTERVAL,
    )));
    let run_id = s.lock().run.as_ref()?.id;
    let call_ref = call_ref.clone();
    let (hub, s) = (Arc::downgrade(hub), Arc::downgrade(s));
    Some(Arc::new(move |chunk: &str| {
        let tail = {
            let mut b = lock(&buf);
            b.0.push_str(chunk);
            if b.0.len() > LIVE_OUTPUT_BUFFER_MAX {
                let keep = crate::util::tail_bytes(&b.0, LIVE_OUTPUT_BUFFER_KEEP).to_string();
                b.0 = keep;
            }
            if b.1.elapsed() < LIVE_OUTPUT_INTERVAL {
                return;
            }
            b.1 = Instant::now();
            crate::util::tail_bytes(&b.0, LIVE_OUTPUT_TAIL).to_string()
        };
        let (Some(hub), Some(s)) = (hub.upgrade(), s.upgrade()) else {
            return;
        };
        let mut st = s.lock();
        if st.closed
            || !crate::ops::registered(&hub, &s)
            || st.run.as_ref().map(|run| run.id) != Some(run_id)
        {
            return;
        }
        let Some(mi) = writable_assistant(&st, &call_ref.message_id) else {
            return;
        };
        let Some(part) = st.messages[mi].parts.get_mut(call_ref.part_index) else {
            return;
        };
        let Part::Tool {
            call_id,
            state: ToolState::Running,
            meta,
            ..
        } = part
        else {
            return;
        };
        if *call_id != call_ref.call_id {
            return;
        }
        let mut m = match meta.take() {
            Some(Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        m.insert(LIVE_OUTPUT_KEY.into(), json!(tail));
        *meta = Some(Value::Object(m));
        hub.emit(
            &s.id,
            SessionEvent::Part {
                message_id: call_ref.message_id.clone(),
                index: call_ref.part_index,
                part: part.clone(),
            },
        );
    }))
}

// ---------------------------------------------------------------------------
// Title
// ---------------------------------------------------------------------------

/// Return the text used to derive a session title, stripping the spawn transport envelope
/// (`[Session created by ...]` / `[When you finish or get blocked ...]`) for spawned child
/// sessions while leaving human prompts untouched.
fn title_source_text(msg: &Message) -> String {
    let raw = msg.raw_text();
    if !matches!(msg.source, MessageSource::Spawn { .. }) {
        return raw;
    }
    let lines: Vec<&str> = raw.lines().collect();
    let mut slice = lines.as_slice();
    while let Some((&first, rest)) = slice.split_first() {
        let trimmed = first.trim();
        if trimmed.is_empty() || trimmed.starts_with(crate::peers::SPAWN_HEADER_PREFIX) {
            slice = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = slice.split_last() {
        let trimmed = last.trim();
        if trimmed.is_empty() || trimmed.starts_with(crate::peers::REPORT_REMINDER_PREFIX) {
            slice = rest;
        } else {
            break;
        }
    }
    let stripped = slice.join("\n");
    if stripped.trim().is_empty() {
        raw
    } else {
        stripped
    }
}

fn maybe_title(hub: &Arc<Hub>, s: &Arc<Session>, st: &mut SessionState, msg: &Message) {
    if st.title_started
        || !matches!(
            msg.source,
            MessageSource::Human | MessageSource::Spawn { .. }
        )
    {
        return;
    }
    let text = title_source_text(msg);
    let Some(first) = text.lines().map(str::trim).find(|l| !l.is_empty()) else {
        return;
    };
    st.title_started = true;
    st.info.title = crate::util::truncate_chars(first, TITLE_MAX_CHARS);
    hub.emit_info(st);
    tokio::spawn(crate::title::generate(hub.clone(), s.clone(), text));
}

#[cfg(test)]
mod tests {
    use super::{
        CANCELLED_OUTPUT, abort, effective_retry_after, submit, title_source_text, wait_idle,
    };
    use crate::peers::{REPORT_REMINDER_PREFIX, spawn_header};
    use crate::session::{cancel_unfinished, new_message, user_message};
    use ref_config::Config;
    use ref_llm::RetryHints;
    use ref_proto::{MessageSource, Part, Role, ToolState};
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn retired_append_is_silent() {
        use crate::ops::tests::{attach_req, fixture};
        use ref_proto::ServerFrame;
        let (hub, a) = fixture(false).await;
        crate::ops::close_session(&hub, &a).await;
        let c = hub.add_conn();
        c.lock().hello = true;
        assert!(
            crate::api::handle(&hub, &c, attach_req(&a, true))
                .await
                .is_ok()
        );
        let b = hub.session(&a.id).expect("reopened");
        c.out.drain();
        let append = |s| {
            super::append_only(
                &hub,
                s,
                user_message(MessageSource::Shell, "late".into(), vec![]),
            )
        };
        append(&a);
        assert!(
            !c.out
                .drain()
                .iter()
                .any(|f| matches!(f, ServerFrame::Event { .. }))
        );
        for s in [&a, &b] {
            let st = s.lock();
            assert!(st.messages.len() == 1 && st.queue.is_empty());
        }
        assert!(hub.store.load(&b.id).is_ok_and(|p| p.messages.len() == 1));
        append(&b);
        assert_eq!(b.lock().messages.len(), 2);
        assert!(super::start_custom_run(&hub, &b, |_, _, _| async {}).is_ok());
        append(&b);
        assert_eq!(b.lock().queue.len(), 1);
        b.lock().queue.clear();
        assert!(wait_idle(&b, crate::ops::SESSION_STOP_WAIT).await);
        b.lock().handoff_queue = Some(Arc::from([]));
        append(&b);
        assert_eq!(b.lock().queue.len(), 1);
        assert!(super::start_custom_run(&hub, &b, |_, _, _| async {}).is_err());
    }

    #[tokio::test]
    async fn retired_custom_run_never_starts() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        for temporary in [true, false] {
            let (hub, s) = crate::ops::tests::fixture(false).await;
            let c = hub.add_conn();
            c.lock().hello = true;
            c.lock().watch_all = true;
            if temporary {
                s.lock().closed = true;
            } else {
                hub.remove_session(&s.id);
            }
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let result = super::start_custom_run(&hub, &s, move |_, _, _| async move {
                count.fetch_add(1, Ordering::SeqCst);
            });
            assert!(wait_idle(&s, crate::ops::SESSION_STOP_WAIT).await);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert!(result.is_err() && s.lock().last_run_id.is_none());
            assert!(
                !c.out
                    .drain()
                    .iter()
                    .any(|f| matches!(f, ref_proto::ServerFrame::Event { .. }))
            );
        }
    }

    #[tokio::test]
    async fn late_output_cannot_reopen_a_finished_call() {
        let (hub, s) = crate::ops::tests::fixture(false).await;
        let c = hub.add_conn();
        c.lock().hello = true;
        c.lock().watch_all = true;
        let part = super::tool_part(
            "call".into(),
            "tool".into(),
            String::new(),
            json!({}),
            String::new(),
            None,
            1,
        );
        let msg = new_message(Role::Assistant, MessageSource::Human, vec![part]);
        let call = super::ToolCallRef {
            message_id: msg.id.clone(),
            call_id: "call".into(),
            part_index: 0,
        };
        s.lock().messages.push(msg);
        assert!(super::start_custom_run(&hub, &s, |_, _, _| async {}).is_ok());
        super::set_state(&hub, &s, &call.message_id, 0, ToolState::Running, None);
        let sink = || super::live_output_sink(&hub, &s, &call, true).expect("output");
        sink()("before");
        let late = sink();
        super::finish_tool(
            &hub,
            &s,
            &call.message_id,
            0,
            ToolState::Done,
            ref_tools::ToolOutput::ok("done"),
        );
        c.out.drain();
        late("after");
        assert!(c.out.drain().is_empty());
        assert!(matches!(
            &s.lock().messages[1].parts[0],
            Part::Tool {
                state: ToolState::Done,
                meta: None,
                ..
            }
        ));
        assert!(wait_idle(&s, crate::ops::SESSION_STOP_WAIT).await);
    }

    #[test]
    fn withdrawal_checks_user_text_but_not_streamed_assistant_text() {
        let mut before = user_message(MessageSource::Human, "a".into(), vec![]);
        let mut after = before.clone();
        after.parts = vec![Part::Text {
            text: "b".into(),
            time: before.time,
        }];
        assert!(!super::same_prompt(&before, &after));
        before.role = Role::Assistant;
        after.role = Role::Assistant;
        assert!(super::same_prompt(&before, &after));
    }

    #[test]
    fn public_diagnostics_preserve_classification_and_hints() {
        use crate::convert::ErrorScope::{Plain, Protected};

        let mut raw = ref_llm::classify_http_error(429, &Default::default(), "private");
        raw.retry_hints = RetryHints {
            header: Some(Duration::from_secs(1)),
            body_field: Some(Duration::from_secs(2)),
            text: Some(Duration::from_secs(3)),
        };
        raw.retry_after = raw.retry_hints.preferred();
        assert!(super::public_error(raw.clone(), Plain).message == raw.message);
        for scope in [Plain.join(Protected), Protected.join(Plain)] {
            let e = super::public_error(raw.clone(), scope);
            assert!(e.message == "HTTP 429: model request failed");
            assert!(e.retryable && !e.context_overflow && !e.cancelled);
            assert!(e.status == raw.status && e.retry_after == raw.retry_after);
            assert!(e.retry_hints == raw.retry_hints);
        }
        let overflow = ref_llm::classify_http_error(413, &Default::default(), "private");
        let e = super::public_error(overflow, Protected);
        assert!(e.context_overflow && !e.retryable && e.message == "Model context limit exceeded");
    }

    #[test]
    fn opaque_inputs_cannot_prove_plain_text() {
        use ref_llm::ApiKind::{Anthropic, OpenAIChat, OpenAIResponses};
        use ref_llm::{ChatMessage, Model, Request, UserContent, build_body};
        use serde_json::Value;

        let super::Prep {
            provider,
            mut model,
            ..
        } = wire_prep(OpenAIChat);
        model.options.insert("temperature".into(), json!(0.3));
        assert!(super::plain_options(&provider, &model));
        for key in [
            "input",
            "messages",
            "body",
            "extraBody",
            "previous_response_id",
        ] {
            model.options.insert(key.into(), json!({}));
            assert!(!super::plain_options(&provider, &model));
            model.options.remove(key);
        }

        let req = Request {
            system: vec!["test".into()],
            messages: vec![ChatMessage::User(vec![UserContent::Text(
                "question".into(),
            )])],
            tools: vec![],
            session_id: "fixed-session".into(),
        };
        let include = json!(["reasoning.encrypted_content"]);
        for api in [OpenAIChat, OpenAIResponses, Anthropic] {
            let super::Prep {
                provider,
                mut model,
                ..
            } = wire_prep(api);
            model.id = "m".into();
            let wire = |m: &Model| {
                build_body(&provider, m, &req).unwrap_or_else(|_| panic!("diagnostic wire"))
            };
            // Compare the entire body against the ordinary spelling. The same
            // session is important: Responses generates a prompt cache key.
            let equivalent = |reasoning, options: Value, sampling: bool| {
                let mut candidate = model.clone();
                candidate.reasoning = reasoning;
                candidate.options = options.as_object().unwrap().clone();
                let mut ordinary = candidate.clone();
                ordinary.options.remove("include");
                ordinary.options.remove("body");
                ordinary.options.remove("extraBody");
                if sampling {
                    if api == Anthropic {
                        ordinary.temperature = Some(0.3);
                    } else {
                        ordinary.options.insert("temperature".into(), json!(0.3));
                    }
                }
                assert!(super::plain_options(&provider, &ordinary));
                let body = wire(&candidate);
                assert!(body == wire(&ordinary));
                if sampling {
                    assert!(body["temperature"] == json!(0.3));
                } else {
                    assert!(body.get("temperature").is_none());
                }
                if api == OpenAIResponses && options.get("include").is_some() {
                    assert!(body["include"] == include);
                } else {
                    assert!(body.get("include").is_none());
                }
                assert!(super::plain_options(&provider, &candidate));
            };
            equivalent(true, json!({"store":false,"include":include}), false);
            equivalent(false, json!({"body":{"temperature":0.3}}), true);
            equivalent(false, json!({"extraBody":{"temperature":0.3}}), true);
            equivalent(
                true,
                json!({"include":include,"body":{"temperature":0.3},
                                    "extraBody":{"temperature":0.3}}),
                true,
            );
            let rejected = |reasoning, options: Value| {
                let mut m = model.clone();
                m.reasoning = reasoning;
                m.options = options.as_object().unwrap().clone();
                assert!(!super::plain_options(&provider, &m));
            };
            for bad in [
                json!(null),
                json!([]),
                json!("reasoning.encrypted_content"),
                json!([false]),
                json!(["other"]),
                json!(["reasoning.encrypted_content", "other"]),
                json!(["reasoning.encrypted_content", "reasoning.encrypted_content"]),
            ] {
                rejected(true, json!({"include":bad}));
            }
            for key in ["body", "extraBody"] {
                for bad in [
                    json!(null),
                    json!(false),
                    json!([]),
                    json!({}),
                    json!({"include":include}),
                    json!({"temperature":null}),
                    json!({"temperature":true}),
                    json!({"temperature":"0.3"}),
                    json!({"temperature":{"input":[]}}),
                    json!({"temperature":0.3,"top_p":0.5}),
                    json!({"temperature":0.3,"messages":[]}),
                ] {
                    rejected(true, json!({(key):bad,"include":include}));
                }
            }
            for key in [
                "messages",
                "input",
                "instructions",
                "system",
                "previousResponseId",
                "previous_response_id",
                "tools",
                "unknown",
            ] {
                rejected(
                    true,
                    json!({(key):"external","include":include,"body":{"temperature":0.3}}),
                );
            }
            for bad in [
                json!({"extraBody":{"temperature":0.5},"body":{"temperature":0.3}}),
                json!({"extraBody":{"temperature":null},"body":{"temperature":0.3}}),
                json!({"extraBody":{"input":[]},"body":{"temperature":0.3}}),
                json!({"temperature":0.5,"body":{"temperature":0.3}}),
                json!({"store":"false","include":include}),
            ] {
                rejected(true, bad);
            }
            let mut sampled = model.clone();
            sampled
                .options
                .insert("body".into(), json!({"temperature":0.3}));
            sampled.temperature = Some(0.5);
            assert!(!super::plain_options(&provider, &sampled));
            sampled.temperature = Some(0.3);
            sampled.options.insert("temperature".into(), json!(0.3));
            assert!(super::plain_options(&provider, &sampled));
            if api == OpenAIResponses {
                for base in [
                    json!({"reasoningEffort":"high","reasoningSummary":"auto"}),
                    json!({"reasoning_effort":" high "}),
                    json!({"reasoning_summary":" auto "}),
                    json!({"reasoningEffort":" ","reasoningSummary":"auto"}),
                    json!({"reasoningEffort":"high","reasoning_effort":"high"}),
                ] {
                    let mut options = base;
                    options["include"] = include.clone();
                    equivalent(false, options, false);
                }
                rejected(false, json!({"include":include}));
                rejected(false, json!({"reasoningEffort":" ","include":include}));
                rejected(false, json!({"effort":"high","include":include}));
                rejected(true, json!({"store":true,"include":include}));
                rejected(true, json!({"reasoning_effort":" none ","include":include}));
                rejected(
                    true,
                    json!({"reasoningEffort":"high","reasoning_effort":"none","include":include}),
                );
                rejected(
                    true,
                    json!({"reasoningSummary":"auto","reasoning_summary":" ","include":include}),
                );
                equivalent(
                    false,
                    json!({"reasoningEffort":"high","reasoningSummary":"auto",
                                         "include":include,"body":{"temperature":0.3}}),
                    true,
                );
            } else {
                equivalent(false, json!({"include":include}), false);
            }
            if api == Anthropic {
                rejected(false, json!({"body":{"temperature":9007199254740993_u64}}));
                for key in ["effort", "reasoningEffort", "reasoning_effort"] {
                    rejected(false, json!({(key):"high","body":{"temperature":0.3}}));
                }
                rejected(
                    false,
                    json!({"thinking":{"type":"disabled"},"body":{"temperature":0.3}}),
                );
                for (id, options) in [
                    ("claude-opus-4-7", json!({})),
                    ("m", json!({"thinking":{"type":"enabled"}})),
                ] {
                    let mut m = model.clone();
                    m.id = id.into();
                    m.options = options.as_object().unwrap().clone();
                    m.temperature = Some(0.3);
                    assert!(wire(&m).get("temperature").is_none());
                    m.temperature = None;
                    m.options.insert("body".into(), json!({"temperature":0.3}));
                    assert!(wire(&m)["temperature"] == json!(0.3));
                    assert!(!super::plain_options(&provider, &m));
                }
            }
        }
    }

    fn wire_prep(api: ref_llm::ApiKind) -> super::Prep {
        let cfg = Arc::new(Config::default());
        let mut tools = crate::toolset::assemble(&cfg, "test", &[]);
        tools.retain(|e| matches!(e.def.name.as_str(), "read" | "write"));
        tools.sort_by(|a, b| a.def.name.cmp(&b.def.name));
        super::Prep {
            cfg,
            provider: ref_llm::Provider {
                api,
                id: "test".into(),
                base_url: String::new(),
                api_key: None,
                headers: Default::default(),
                proxy: ref_llm::ProxySetting::Direct,
                set_cache_key: true,
                chunk_timeout: Duration::ZERO,
            },
            model: ref_llm::Model {
                id: "test".into(),
                context: 0,
                output: 0,
                images: false,
                reasoning: false,
                options: Default::default(),
                temperature: None,
                top_p: None,
            },
            model_ref: Default::default(),
            agent: "test".into(),
            cwd: String::new(),
            system: vec!["test".into()],
            tools,
        }
    }

    #[test]
    fn wire_read_is_the_effective_choice() {
        use ref_llm::ApiKind::{Anthropic, OpenAIChat, OpenAIResponses};
        use ref_llm::{ChatMessage, Request, UserContent, build_body};
        use serde_json::Value;

        for api in [OpenAIChat, OpenAIResponses, Anthropic] {
            let mut p = wire_prep(api);
            let shell = Request {
                system: p.system.clone(),
                messages: vec![],
                tools: p.tools.iter().map(|e| e.def.clone()).collect(),
                session_id: "test".into(),
            };
            let Ok(expected) = build_body(&p.provider, &p.model, &shell) else {
                panic!("wire baseline");
            };
            let read = &expected["tools"][0];
            let write = &expected["tools"][1];
            let mut check = |options: Value, allow: bool| {
                p.model.options = options.as_object().expect("fixture").clone();
                for vision in [true, false] {
                    p.model.images = vision;
                    let mut parts = vec![UserContent::Text("test".into())];
                    if vision {
                        let image = ref_proto::ImageData::new("image/png", "AA==");
                        parts.push(UserContent::Image(image));
                    }
                    let req = Request {
                        messages: vec![ChatMessage::User(parts)],
                        ..shell.clone()
                    };
                    let Ok(body) = build_body(&p.provider, &p.model, &req) else {
                        panic!("wire request");
                    };
                    assert!(
                        super::permits_read(api, &body, &expected) == allow,
                        "actual"
                    );
                    assert!(super::wire_read_available(&p, &shell) == allow, "shell");
                }
            };
            check(json!({}), true);
            check(
                json!({"body":{"tools":[write,read],"temperature":0.3}}),
                true,
            );
            check(json!({"extraBody":{"tools":[read]}}), true);
            let mut fake = read.clone();
            let schema = match api {
                OpenAIChat => &mut fake["function"]["parameters"],
                OpenAIResponses => &mut fake["parameters"],
                Anthropic => &mut fake["input_schema"],
            };
            *schema = json!({});
            for tools in [
                json!([]),
                json!(null),
                json!([read, read]),
                json!([fake]),
                json!([write]),
            ] {
                check(json!({"body":{"tools":tools}}), false);
            }
            for bad in [
                json!({"tool_choice":null}),
                json!({"tool_choice":"none"}),
                json!({"function_call":"none"}),
                json!({"functions":[]}),
                json!({"allowedTools":["write"]}),
            ] {
                check(json!({"extraBody":bad}), false);
            }
            if api == Anthropic {
                let forced = json!({"type":"tool","name":"read"});
                check(json!({"tools":[],"disableParallelToolUse":true}), true);
                check(json!({"body":{"tool_choice":forced}}), true);
                check(json!({"body":{"tool_choice":{"type":"any"}}}), true);
                let conflict = json!({"type":"auto","name":"read"});
                check(json!({"body":{"tool_choice":conflict}}), false);
                check(
                    json!({"extraBody":{"tools":[]},"body":{"tools":[read]}}),
                    true,
                );
                for mode in ["enabled", "adaptive"] {
                    check(json!({"thinking":{"type":mode}}), true);
                    let opts = json!({"thinking":{"type":mode},"body":{"tool_choice":forced}});
                    check(opts, false);
                    check(
                        json!({"thinking":{"type":mode},"body":{"tool_choice":{"type":"any"}}}),
                        false,
                    );
                    for field in ["temperature", "top_p"] {
                        let mut opts = json!({"thinking":{"type":mode},"body":{}});
                        opts["body"][field] = json!(0.3);
                        check(opts, false);
                    }
                }
                let active = json!({"type":"enabled","budget_tokens":1024});
                let adaptive = json!({"type":"adaptive"});
                let disabled = json!({"type":"disabled"});
                for thinking in [
                    json!(null),
                    json!("disabled"),
                    json!({"type":"unknown"}),
                    json!({"type":"enabled"}),
                    json!({"type":"enabled","budgetTokens":1024}),
                    json!({"type":"enabled","budget_tokens":1024,"budgetTokens":1024}),
                    json!({"type":"enabled","budget_tokens":1024,"other":true}),
                    json!({"type":"disabled","budget_tokens":1024}),
                    json!({"type":"adaptive","display":false}),
                    json!({"type":"adaptive","display":"other"}),
                    json!({"type":"adaptive","budgetTokens":1024}),
                    json!({"type":"adaptive","other":true}),
                ] {
                    check(json!({"body":{"thinking":thinking}}), false);
                }
                for budget in [
                    json!(null),
                    json!(false),
                    json!("1024"),
                    json!(1024.0),
                    json!(-1),
                    json!(0),
                    json!(1023),
                    json!(32000),
                    json!(32001),
                ] {
                    check(
                        json!({"body":{"thinking":{"type":"enabled","budget_tokens":budget}}}),
                        false,
                    );
                }
                for thinking in [&active, &adaptive] {
                    for limit in [
                        json!(null),
                        json!(true),
                        json!("2048"),
                        json!(2048.0),
                        json!(-1),
                        json!(0),
                    ] {
                        check(
                            json!({"body":{"thinking":thinking,"max_tokens":limit}}),
                            false,
                        );
                    }
                    let mut missing = expected.clone();
                    missing["thinking"] = thinking.clone();
                    missing.as_object_mut().unwrap().remove("max_tokens");
                    assert!(!super::permits_read(api, &missing, &expected));
                    for parallel in [true, false] {
                        let choice = json!({"type":"auto","disable_parallel_tool_use":parallel});
                        check(
                            json!({"body":{"thinking":thinking,"tool_choice":choice}}),
                            true,
                        );
                    }
                }
                check(
                    json!({"body":{"thinking":disabled,"tool_choice":forced}}),
                    true,
                );
                check(json!({"body":{"thinking":active,"max_tokens":1024}}), false);
                check(
                    json!({"body":{"thinking":active,"max_tokens":1025,
                                     "tool_choice":{"type":"auto"}}}),
                    true,
                );
                check(
                    json!({"thinking":{"type":"enabled","budgetTokens":2048},
                             "body":{"thinking":adaptive}}),
                    false,
                );
                check(
                    json!({"extraBody":{"thinking":active},"body":{"thinking":adaptive}}),
                    false,
                );
                check(json!({"effort":"high","disableParallelToolUse":true}), true);
                check(
                    json!({"extraBody":{"thinking":{"type":"enabled","budget_tokens":false}},
                             "body":{"thinking":{"type":"enabled","budget_tokens":2048}}}),
                    true,
                );
                for budget in [10, 40000] {
                    check(
                        json!({"thinking":{"type":"enabled","budgetTokens":budget}}),
                        true,
                    );
                }
                let mut cached = read.clone();
                cached["cache_control"] = json!({"type":"ephemeral"});
                check(json!({"body":{"tools":[cached]}}), true);
                cached["cache_control"]["other"] = json!(true);
                check(json!({"body":{"tools":[cached]}}), false);
                continue;
            }
            let function = |name| match api {
                OpenAIChat => json!({"type":"function","function":{"name":name}}),
                _ => json!({"type":"function","name":name}),
            };
            check(json!({"toolChoice":"none"}), false);
            check(
                json!({"tool_choice":"required","parallelToolCalls":false}),
                true,
            );
            check(
                json!({"tool_choice":"none","body":{"tool_choice":"auto"}}),
                true,
            );
            check(json!({"tool_choice":function("read")}), true);
            check(json!({"tool_choice":function("write")}), false);
            for (tools, allow) in [
                (json!([function("read"), function("write")]), true),
                (json!([function("read"), function("read")]), false),
                (json!([function("write")]), false),
                (json!([function("read"), function("unknown")]), false),
            ] {
                let chat = json!({
                    "type":"allowed_tools", "allowed_tools":{"mode":"auto","tools":tools}
                });
                let responses = json!({"type":"allowed_tools","mode":"required","tools":tools});
                check(
                    json!({"body":{"tool_choice":chat}}),
                    allow && api == OpenAIChat,
                );
                check(
                    json!({"body":{"tool_choice":responses}}),
                    allow && api == OpenAIResponses,
                );
            }
        }
    }

    #[tokio::test]
    async fn no_new_run_after_shutdown_cancelled() {
        let name = format!("ref-engine-shutdown-{}", crate::util::random_hex(6));
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.config_loader = Arc::new(|_| Config::default());
        let hub = crate::Hub::new(opts);
        let create = crate::ops::CreateOpts {
            cwd: dir.to_string_lossy().to_string(),
            agent: None,
            model: None,
            name: None,
            unique_suffix: false,
            parent: None,
            must_report: false,
            goal: None,
        };
        let s = crate::ops::create_session(&hub, create).await.unwrap();
        let human = |text: &str| user_message(MessageSource::Human, text.into(), vec![]);
        submit(&hub, &s, human("running"));
        assert!(submit(&hub, &s, human("queued")));

        hub.shutdown.cancel();
        abort(&hub, &s, true);
        assert!(wait_idle(&s, Duration::from_secs(5)).await);

        {
            let st = s.lock();
            assert!(st.run.is_none());
            assert_eq!(st.queue.len(), 1);
        }
        let persisted = s.persisted().messages;
        assert_eq!(persisted.last().unwrap().raw_text(), "queued");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn effective_retry_after_follows_toggles_and_header_first_precedence() {
        let hints = RetryHints {
            header: Some(Duration::from_secs(5)),
            body_field: Some(Duration::from_secs(15)),
            text: Some(Duration::from_secs(30)),
        };
        let mut cfg = Config::default();
        assert_eq!(
            effective_retry_after(&cfg, &hints),
            Some(Duration::from_secs(5))
        );

        cfg.retry_respect_headers = false;
        assert_eq!(
            effective_retry_after(&cfg, &hints),
            Some(Duration::from_secs(15))
        );

        cfg.retry_respect_body_fields = false;
        assert_eq!(
            effective_retry_after(&cfg, &hints),
            Some(Duration::from_secs(30))
        );

        cfg.retry_parse_error_text = false;
        assert_eq!(effective_retry_after(&cfg, &hints), None);

        // Re-enabling headers still beats text even when body_field is disabled.
        cfg.retry_respect_headers = true;
        cfg.retry_parse_error_text = true;
        assert_eq!(
            effective_retry_after(&cfg, &hints),
            Some(Duration::from_secs(5))
        );
    }

    #[test]
    fn title_source_text_strips_spawn_envelope_and_preserves_body() {
        let spawn = || MessageSource::Spawn {
            from_id: "ses_parent".into(),
            from_name: "workspace-9a7a".into(),
        };
        let wrapped = format!(
            "{}\n\nFix parser off-by-one bug\nInspect src/parser.rs\n\n{REPORT_REMINDER_PREFIX}, report the result to \"workspace-9a7a\" with send_message (to: \"ses_parent\").]",
            spawn_header("workspace-9a7a", "ses_parent")
        );
        let msg = user_message(spawn(), wrapped, vec![]);
        assert_eq!(
            title_source_text(&msg),
            "Fix parser off-by-one bug\nInspect src/parser.rs"
        );

        // Spawn without report reminder (must_report = false).
        let no_reminder = format!(
            "{}\nAudit auth middleware",
            spawn_header("workspace-9a7a", "ses_parent")
        );
        let msg_no_reminder = user_message(spawn(), no_reminder, vec![]);
        assert_eq!(title_source_text(&msg_no_reminder), "Audit auth middleware");

        // Envelope-only text falls back gracefully to the original text.
        let empty_body = format!(
            "{}\n{REPORT_REMINDER_PREFIX}, report back.]",
            spawn_header("workspace-9a7a", "ses_parent")
        );
        let msg_empty = user_message(spawn(), empty_body.clone(), vec![]);
        assert_eq!(title_source_text(&msg_empty), empty_body);
    }

    #[test]
    fn title_source_text_preserves_human_prompt_untouched() {
        let plain = "Investigate timeout in worker pool\nSee logs";
        let msg = user_message(MessageSource::Human, plain.into(), vec![]);
        assert_eq!(title_source_text(&msg), plain);

        // Even if a human types text starting with the spawn header prefix, keep it verbatim.
        let spoofed = format!(
            "{}\nActual text\n{REPORT_REMINDER_PREFIX}, report back.]",
            spawn_header("workspace-9a7a", "ses_parent")
        );
        let msg_spoofed = user_message(MessageSource::Human, spoofed.clone(), vec![]);
        assert_eq!(title_source_text(&msg_spoofed), spoofed);
    }

    #[test]
    fn cancel_unfinished_skips_protected_tool_part_and_cancels_others() {
        let make_tool = |call_id: &str, state: ToolState| Part::Tool {
            call_id: call_id.into(),
            name: "ref_update".into(),
            purpose: "apply update".into(),
            input: json!({"action": "apply"}),
            raw_input: r#"{"action":"apply"}"#.into(),
            state,
            output: None,
            meta: None,
            images: vec![],
            time: 100,
            time_end: None,
            run_at: None,
            provider_data: None,
        };

        let mut msg1 = new_message(
            Role::Assistant,
            MessageSource::Human,
            vec![
                make_tool("call_keep", ToolState::Running),
                make_tool("call_cancel_same_msg", ToolState::Running),
                make_tool("call_done", ToolState::Done),
            ],
        );
        msg1.id = "msg_1".into();

        let mut msg2 = new_message(
            Role::Assistant,
            MessageSource::Human,
            vec![make_tool("call_cancel_other_msg", ToolState::Streaming)],
        );
        msg2.id = "msg_2".into();

        let mut msgs = vec![msg1, msg2];
        let changed = cancel_unfinished(&mut msgs, CANCELLED_OUTPUT, Some(("msg_1", 0)));
        assert!(changed);

        // Protected (msg_1, 0) stays Running with no output or time_end.
        match &msgs[0].parts[0] {
            Part::Tool {
                state,
                output,
                time_end,
                ..
            } => {
                assert_eq!(*state, ToolState::Running);
                assert!(output.is_none());
                assert!(time_end.is_none());
            }
            other => panic!("unexpected part: {other:?}"),
        }

        // Other unfinished tool in the same message is cancelled.
        match &msgs[0].parts[1] {
            Part::Tool {
                state,
                output,
                time_end,
                ..
            } => {
                assert_eq!(*state, ToolState::Cancelled);
                assert_eq!(output.as_deref(), Some(CANCELLED_OUTPUT));
                assert!(time_end.is_some());
            }
            other => panic!("unexpected part: {other:?}"),
        }

        // Already-final tool stays Done.
        match &msgs[0].parts[2] {
            Part::Tool { state, .. } => assert_eq!(*state, ToolState::Done),
            other => panic!("unexpected part: {other:?}"),
        }

        // Unfinished tool in another message is also cancelled.
        match &msgs[1].parts[0] {
            Part::Tool {
                state,
                output,
                time_end,
                ..
            } => {
                assert_eq!(*state, ToolState::Cancelled);
                assert_eq!(output.as_deref(), Some(CANCELLED_OUTPUT));
                assert!(time_end.is_some());
            }
            other => panic!("unexpected part: {other:?}"),
        }

        // Running again with the same skip reports no further changes.
        assert!(!cancel_unfinished(
            &mut msgs,
            CANCELLED_OUTPUT,
            Some(("msg_1", 0))
        ));
    }
}
