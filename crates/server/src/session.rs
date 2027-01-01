//! Live session state and persistence glue.

use crate::store::Persisted;
use crate::util::lock;
use ref_config::Config;
use ref_proto::{
    Message, MessageSource, Part, PermissionRequest, QuestionRequest, Role, SessionEvent,
    SessionInfo, SessionStatus, ToolState,
};
use ref_tools::HashStore;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;

pub struct RunHandle {
    pub cancel: CancellationToken,
    pub retry_now: Arc<Notify>,
    pub id: u64,
    pub(crate) undo_removed: Option<Arc<std::sync::OnceLock<String>>>,
}

/// A client's answer to a permission request.
#[derive(Debug, Clone, Copy)]
pub struct PermReply {
    pub allow: bool,
    /// Also allow the tool for the rest of the session.
    pub always: bool,
}

pub struct PendingPerm {
    pub request: PermissionRequest,
    pub tx: Option<oneshot::Sender<PermReply>>,
}

/// A `question` call waiting for the user's answer.
pub struct PendingQuestion {
    pub request: QuestionRequest,
    /// `None` is "dismissed".
    pub tx: Option<oneshot::Sender<crate::question::Reply>>,
}

/// A delayed tool call waiting out its pre-execution timer (can be woken early to run now).
pub struct PendingDelay {
    pub call_id: String,
    pub tx: oneshot::Sender<()>,
}

pub struct SessionState {
    pub info: SessionInfo,
    pub messages: Vec<Message>,
    /// User / peer messages that arrived while a run was active.
    pub queue: VecDeque<Message>,
    /// Accepted messages held outside the queue until the handoff settles.
    pub(crate) handoff_queue: Option<Arc<[Message]>>,
    pub run: Option<RunHandle>,
    /// Retained across idle so a second start and finish cannot look like the first.
    pub(crate) last_run_id: Option<u64>,
    pub perms: Vec<PendingPerm>,
    pub questions: Vec<PendingQuestion>,
    pub pending_delay: Option<PendingDelay>,
    /// Tools allowed for the rest of the session ("always").
    pub always: HashSet<String>,
    pub cfg: Arc<Config>,
    /// Held by in-flight reloads so changing a selection back cannot revive a plan.
    pub(crate) route_epoch: Arc<()>,
    /// Cached system prompt parts (kept byte-identical between requests).
    pub system: Option<Vec<String>>,
    /// must_report: whether the session has reported since the last relevant user input.
    pub reported: bool,
    /// Consecutive must_report reminders.
    pub reminders: u32,
    /// The recommend-compaction notice was issued in the current context epoch (persisted;
    /// reset by compaction).
    pub context_notice: bool,
    /// The notice is due and will be appended at the next safe point.
    pub(crate) notice_pending: bool,
    /// Summary requested by the `compact_context` tool, applied after the current tool batch.
    pub(crate) pending_compact: Option<String>,
    /// Abort requested by a user (do not auto-start a new run for queued messages).
    pub user_aborted: bool,
    pub title_started: bool,
    pub title_manual: bool,
    pub closed: bool,
    /// The agent switch the model was or will be told about (see `agent_switch`).
    pub agent_switch: Option<crate::agent_switch::AgentSwitch>,
    /// Whether the session's model was explicitly chosen rather than inherited from agent/config default.
    pub model_explicit: bool,
    pub(crate) history_barrier: bool,
    /// Display projection of the barrier at W-1; never history or a prompt.
    pub(crate) dup_anchor: Option<Message>,
    pub(crate) text_base: Arc<crate::store::TextBase>,
    /// Window, summary ID, prompt ID and binding of a new text-only RPC prompt.
    pub(crate) fresh_goal_text: Option<(u64, Option<String>, String, [u8; 32])>,
    /// 0-based sequence index of `messages[0]` in the persisted transcript.
    pub window_start_seq: u64,
    /// Persist the session row even when `messages` is empty (used when stashing empty sessions).
    pub force_persist: bool,
}
pub struct Session {
    pub id: String,
    pub state: Mutex<SessionState>,
    pub hashes: Arc<HashStore>,
}

impl Session {
    pub fn new(
        info: SessionInfo,
        messages: Vec<Message>,
        cfg: Arc<Config>,
        reported: bool,
        context_notice: bool,
    ) -> Arc<Session> {
        Arc::new(Session {
            id: info.id.clone(),
            hashes: Arc::new(HashStore::new()),
            state: Mutex::new(SessionState {
                title_started: !info.title.is_empty(),
                title_manual: false,
                info,
                messages,
                queue: VecDeque::new(),
                handoff_queue: None,
                run: None,
                last_run_id: None,
                perms: Vec::new(),
                questions: Vec::new(),
                pending_delay: None,
                always: HashSet::new(),
                cfg,
                route_epoch: Arc::new(()),
                system: None,
                reported,
                reminders: 0,
                context_notice,
                notice_pending: false,
                pending_compact: None,
                user_aborted: false,
                closed: false,
                agent_switch: None,
                model_explicit: false,
                window_start_seq: 0,
                history_barrier: false,
                dup_anchor: None,
                text_base: crate::store::TextBase::fresh(),
                fresh_goal_text: None,
                force_persist: false,
            }),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, SessionState> {
        lock(&self.state)
    }

    pub fn info(&self) -> SessionInfo {
        self.lock().info.clone()
    }

    /// Inspection only. Writers must use `persisted_locked` and enqueue before unlocking.
    pub fn persisted(&self) -> Persisted {
        let st = self.lock();
        if let Some(snapshot) = st.persisted_locked() {
            return snapshot;
        }
        // Keep both versions visible for inspection, never resolve a conflict by ID.
        tracing::warn!("conflicting messages in handoff snapshot");
        let mut all = st.messages.clone();
        all.extend(st.handoff_queue.iter().flat_map(|q| q.iter()).cloned());
        all.extend(st.queue.iter().cloned());
        st.snapshot(all)
    }
}

pub(crate) fn same_handoff_message(a: &Message, b: &Message) -> bool {
    a == b
}

fn with_handoff(
    history: &[Message],
    held: &[Message],
    queue: &VecDeque<Message>,
) -> Option<Vec<Message>> {
    let mut seen = HashMap::new();
    for m in history {
        if seen.insert(&m.id, m).is_some() {
            return None; // Never change the physical sequence of existing history.
        }
    }
    let mut messages = history.to_vec();
    for m in held.iter().chain(queue) {
        if let Some(previous) = seen.insert(&m.id, m) {
            if !same_handoff_message(previous, m) {
                return None;
            }
            continue;
        }
        messages.push(m.clone());
    }
    Some(messages)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MidLocation {
    Absent,
    Message(usize),
    Queued(usize),
}

impl SessionState {
    pub(crate) fn invalidate_route(&mut self) {
        self.route_epoch = Arc::new(());
    }

    /// Local index of the first message outside the frozen physical prefix.
    pub(crate) fn writable_from(&self) -> Option<usize> {
        let offset = self.text_base.floor().saturating_sub(self.window_start_seq);
        let first = usize::try_from(offset).ok()?;
        (first <= self.messages.len()).then_some(first)
    }

    pub(crate) fn persisted_locked(&self) -> Option<Persisted> {
        let messages = if let Some(held) = &self.handoff_queue {
            with_handoff(&self.messages, held, &self.queue)?
        } else {
            let mut messages = self.messages.clone();
            messages.extend(self.queue.iter().cloned());
            messages
        };
        Some(self.snapshot(messages))
    }

    fn snapshot(&self, messages: Vec<Message>) -> Persisted {
        let mut info = self.info.clone();
        info.live = false;
        info.attached = 0;
        info.status = SessionStatus::Idle;
        info.busy_since = None;
        Persisted {
            info,
            messages,
            reported: self.reported,
            context_notice: self.context_notice,
            model_explicit: self.model_explicit,
            window_start_seq: self.window_start_seq,
            force_persist: self.force_persist,
            revision: None,
        }
    }

    /// Append a message to the history, updating must_report bookkeeping.
    pub(crate) fn push_message(&mut self, msg: Message) {
        if msg.role == Role::User {
            match &msg.source {
                MessageSource::Reminder => {}
                MessageSource::Human | MessageSource::Spawn { .. } => {
                    self.reported = false;
                    self.reminders = 0;
                }
                MessageSource::Peer { from_id, .. } => {
                    // A request from the parent needs a new report; other peers don't.
                    if self.info.parent.as_deref() == Some(from_id.as_str()) {
                        self.reported = false;
                    }
                    self.reminders = 0;
                }
                MessageSource::Compaction
                | MessageSource::Shell
                | MessageSource::Instructions { .. } => {}
            }
        }
        self.info.updated_at = ref_proto::now_ms();
        self.messages.push(msg);
    }

    /// The user aborted the run or closed the session: they know it ended, so no notification.
    pub(crate) fn stopped_by_user(&self) -> bool {
        self.user_aborted || self.closed
    }

    pub(crate) fn find_message(&self, id: &str) -> Option<usize> {
        self.messages.iter().rposition(|m| m.id == id)
    }

    /// Resident half of an ID proof. An unsettled handoff is not a second
    /// source of authority, even when the two copies are byte-identical.
    pub(crate) fn unique_mid(&self, mid: &str) -> Option<MidLocation> {
        if !crate::store::valid_id(mid)
            || self.text_base.ambiguous(mid)
            || self.window_start_seq < self.text_base.id_floor()
            || self
                .handoff_queue
                .as_ref()
                .is_some_and(|q| q.iter().any(|m| m.id == mid))
        {
            return None;
        }
        let mut hits = self
            .messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.id == mid)
            .map(|(i, _)| MidLocation::Message(i))
            .chain(
                self.queue
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| m.id == mid)
                    .map(|(i, _)| MidLocation::Queued(i)),
            );
        let first = hits.next().unwrap_or(MidLocation::Absent);
        hits.next().is_none().then_some(first)
    }

    /// 0-based sequence index of the last compaction summary message, if any.
    pub(crate) fn last_compaction_seq(&self) -> Option<u64> {
        self.messages
            .iter()
            .rposition(|m| m.role == Role::User && m.source == MessageSource::Compaction)
            .map(|idx| self.window_start_seq + idx as u64)
    }

    pub(crate) fn display_page(&self, limit: Option<u32>) -> Vec<Message> {
        if self.history_barrier && self.window_start_seq > 0 && self.messages.is_empty() {
            return self.dup_anchor.iter().cloned().collect();
        }
        page(&self.messages, self.messages.len(), limit).0
    }

    /// Bounded candidate suffix with images stripped to stubs, without per-message JSON sizing.
    /// Call `trim_snapshot_page_bytes` outside the session lock to enforce `PAGE_BYTES`.
    pub(crate) fn display_page_candidates(&self, limit: Option<u32>) -> Vec<Message> {
        if self.history_barrier && self.window_start_seq > 0 && self.messages.is_empty() {
            return self.dup_anchor.iter().cloned().collect();
        }
        let limit = limit.map_or(PAGE_DEFAULT, |l| (l as usize).clamp(1, PAGE_MAX));
        let start = self.messages.len().saturating_sub(limit);
        self.messages[start..]
            .iter()
            .map(|m| {
                let mut m = m.clone();
                m.strip_image_data();
                m
            })
            .collect()
    }

    /// `Reset` event with the newest page of messages.
    pub(crate) fn reset_event(&self) -> SessionEvent {
        let total_messages = self.window_start_seq + self.messages.len() as u64;
        let messages = self.display_page(None);
        let start_seq = total_messages.saturating_sub(messages.len() as u64);
        let more_before = start_seq > 0;
        SessionEvent::Reset {
            messages,
            more_before,
            total_messages,
            start_seq,
            layout_metas: Vec::new(),
            last_compaction_seq: self.last_compaction_seq(),
        }
    }
}

/// A display anchor at the damaged row's physical position, never persisted.
pub(crate) fn history_gap(seq: u64) -> Message {
    Message {
        id: format!("history-gap@{seq}"),
        role: Role::User,
        time: 0,
        time_end: None,
        source: MessageSource::Reminder,
        parts: vec![Part::Text {
            text: "此条历史已损坏，原记录已保留。".into(),
            time: 0,
        }],
        model: None,
        agent: None,
        usage: None,
        error: None,
        goal_context: None,
    }
}

/// Messages per page when the client does not say (`Attach`, `Messages`, `Reset`).
pub(crate) use ref_proto::{PAGE_DEFAULT, PAGE_MAX};
pub(crate) const PAGE_BYTES: usize = 1 << 20;

/// The newest messages of `messages[..end]` that fit one page, with images as stubs, and
/// whether older messages remain. At least one message unless `end` is 0.
pub(crate) fn page(messages: &[Message], end: usize, limit: Option<u32>) -> (Vec<Message>, bool) {
    let limit = limit.map_or(PAGE_DEFAULT, |l| (l as usize).clamp(1, PAGE_MAX));
    let end = end.min(messages.len());
    let mut out = Vec::new();
    let mut bytes = 0;
    for m in messages[..end].iter().rev() {
        if out.len() >= limit || bytes >= PAGE_BYTES {
            break;
        }
        let mut m = m.clone();
        m.strip_image_data();
        bytes += serde_json::to_string(&m).expect("Message serializes").len();
        out.push(m);
    }
    out.reverse();
    let more = end > out.len();
    (out, more)
}

/// Enforces `PAGE_BYTES` on a snapshot's candidate suffix outside the session lock, keeping at
/// least the newest message even if it alone exceeds `PAGE_BYTES`, and updates `start_seq` and
/// `more_before` to match `page()`.
pub(crate) fn trim_snapshot_page_bytes(snapshot: &mut ref_proto::SessionSnapshot) {
    let mut keep = 0usize;
    let mut bytes = 0usize;
    for m in snapshot.messages.iter().rev() {
        if bytes >= PAGE_BYTES {
            break;
        }
        bytes += serde_json::to_string(m).expect("Message serializes").len();
        keep += 1;
    }
    if keep < snapshot.messages.len() {
        let drop_count = snapshot.messages.len() - keep;
        snapshot.messages.drain(..drop_count);
        snapshot.start_seq = snapshot
            .total_messages
            .saturating_sub(snapshot.messages.len() as u64);
        snapshot.more_before = snapshot.start_seq > 0;
    }
}

/// Forward slice of `messages[start..end]` capped at `limit` and `PAGE_BYTES` (at least one
/// message if `start < end`), with images replaced by stubs.
pub(crate) fn page_forward(
    messages: &[Message],
    start: usize,
    end: usize,
    limit: Option<u32>,
) -> Vec<Message> {
    let limit = limit.map_or(PAGE_DEFAULT, |l| (l as usize).clamp(1, PAGE_MAX));
    let start = start.min(messages.len());
    let end = end.min(messages.len());
    let mut out = Vec::new();
    let mut bytes = 0;
    for m in messages.get(start..end).into_iter().flatten() {
        if out.len() >= limit || (!out.is_empty() && bytes >= PAGE_BYTES) {
            break;
        }
        let mut m = m.clone();
        m.strip_image_data();
        bytes += serde_json::to_string(&m).expect("Message serializes").len();
        out.push(m);
        if bytes >= PAGE_BYTES {
            break;
        }
    }
    out
}
/// Marks unfinished tool parts as cancelled (used after loading from disk / abort),
/// optionally skipping a single `(message_id, part_index)` entry (e.g. a cross-restart
/// update tool call kept `Running` until settled after restart).
pub(crate) fn cancel_unfinished(
    messages: &mut [Message],
    output: &str,
    skip: Option<(&str, usize)>,
) -> bool {
    let mut changed = false;
    let now = ref_proto::now_ms();
    for m in messages {
        for (idx, p) in m.parts.iter_mut().enumerate() {
            if skip.is_some_and(|(mid, pidx)| m.id == mid && idx == pidx) {
                continue;
            }
            if let Part::Tool {
                state,
                output: out,
                time_end,
                run_at,
                ..
            } = p
                && !state.is_final()
            {
                *state = ToolState::Cancelled;
                if out.is_none() {
                    *out = Some(output.to_string());
                }
                *time_end = Some(now);
                *run_at = None;
                changed = true;
            }
        }
    }
    changed
}

/// How the harness's own reminders to the model start.
pub(crate) const REMINDER_PREFIX: &str = "[Reminder]";

/// New message without model, usage or error, created now.
pub fn new_message(role: Role, source: MessageSource, parts: Vec<Part>) -> Message {
    Message {
        id: crate::util::new_msg_id(),
        role,
        time: ref_proto::now_ms(),
        time_end: None,
        source,
        parts,
        model: None,
        agent: None,
        usage: None,
        error: None,
        goal_context: None,
    }
}

/// Plain user message.
pub fn user_message(
    source: MessageSource,
    text: String,
    images: Vec<ref_proto::ImageData>,
) -> Message {
    let now = ref_proto::now_ms();
    let mut parts = vec![Part::Text { text, time: now }];
    for img in images {
        parts.push(Part::Image {
            image: img,
            name: None,
        });
    }
    let mut message = new_message(Role::User, source, parts);
    message.time = now;
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_snapshot_preserves_order_and_rejects_rebinding() {
        let prompt = |text: &str| user_message(MessageSource::Human, text.into(), vec![]);
        let history = [prompt("first")];
        let held = [history[0].clone(), prompt("held")];
        let mut queue = VecDeque::from([held[1].clone(), prompt("later")]);
        let snapshot = with_handoff(&history, &held, &queue).expect("snapshot");
        assert!(
            snapshot
                .iter()
                .map(Message::raw_text)
                .eq(["first", "held", "later"])
        );
        queue[0].time += 1;
        assert!(with_handoff(&history, &held, &queue).is_none());
        queue[0] = prompt("other");
        queue[0].id.clone_from(&history[0].id);
        assert!(with_handoff(&history, &held, &queue).is_none());
    }
}
