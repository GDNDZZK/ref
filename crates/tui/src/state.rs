//! Client-side mirror of a session: applies `SessionEvent`s and manages the contiguous message window.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ref_proto::{
    ImageData, Message, MessageLayoutMeta, MessageSource, Part, PermissionRequest, QuestionRequest,
    Role, SessionEvent, SessionInfo, SessionSnapshot, SessionStatus,
};

use crate::ui::JumpTarget;
use crate::ui::chat::ChatState;
use crate::util::apply_delta;

/// Default page size when fetching messages.
pub const DEFAULT_PAGE_SIZE: usize = 100;
/// Default resident message window size (`0` = unlimited / no eviction).
pub const DEFAULT_MESSAGE_WINDOW_SIZE: usize = 50;
const _: () =
    assert!(SessionView::page_size_for(DEFAULT_MESSAGE_WINDOW_SIZE) <= ref_proto::PAGE_MAX);
/// Debounce before sending a viewport-driven `Request::Messages` range query.
pub const RANGE_DEBOUNCE: Duration = Duration::from_millis(80);

/// How many recent messages are compared with queued prompt text.
const QUEUED_MATCH_WINDOW: usize = 20;

static VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_version() -> u64 {
    VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
/// A prompt sent while the session was busy, not yet appended by the server.
#[derive(Debug, Clone)]
pub struct Queued {
    /// Client-local key (click target identity; `id` is unknown until the server answers).
    pub key: u64,
    /// Server message id (from the `Prompt` response).
    pub id: Option<String>,
    pub text: String,
    pub images: Vec<ImageData>,
    /// Delete clicked: waiting for the server (or for `id`).
    pub removing: bool,
    /// Sender when it is not a prompt of the user (another session, a reminder). Such rows
    /// are shown only; they cannot be removed.
    pub from: Option<String>,
    /// Sender session ID when queued by another session (for live `session_label` lookup).
    pub from_id: Option<String>,
}

impl Queued {
    pub fn new(text: String, images: Vec<ImageData>) -> Self {
        Queued {
            key: next_version(),
            id: None,
            text,
            images,
            removing: false,
            from: None,
            from_id: None,
        }
    }

    fn from_message(m: &Message) -> Self {
        let images = m
            .parts
            .iter()
            .filter_map(|p| {
                if let Part::Image { image, .. } = p {
                    Some(image.clone())
                } else {
                    None
                }
            })
            .collect();
        let mut q = Queued::new(m.raw_text(), images);
        q.id = Some(m.id.clone());
        q.from = match &m.source {
            MessageSource::Human => None,
            MessageSource::Peer { from_name, .. } | MessageSource::Spawn { from_name, .. } => {
                Some(from_name.clone())
            }
            MessageSource::Reminder => Some("reminder".into()),
            MessageSource::Shell => Some("shell".into()),
            MessageSource::Compaction => Some("compaction".into()),
            MessageSource::Instructions { .. } => Some("instructions".into()),
        };
        q.from_id = match &m.source {
            MessageSource::Peer { from_id, .. } | MessageSource::Spawn { from_id, .. } => {
                Some(from_id.clone())
            }
            _ => None,
        };
        q
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactionStreamState {
    pub active: bool,
    pub model: Option<String>,
    pub note: Option<String>,
    pub reasoning: String,
    pub text: String,
}

impl CompactionStreamState {
    pub fn clear(&mut self) {
        self.active = false;
        self.model = None;
        self.note = None;
        self.reasoning.clear();
        self.text.clear();
    }
}

#[derive(Debug, Clone)]
pub struct JumpProbeState {
    pub target: JumpTarget,
    /// Candidate 0-based `seq` values in descending order (newest first), or `None` when
    /// `older_meta` was absent and we scan backwards sequentially from `next_end`.
    pub candidates: Option<Vec<u64>>,
    /// Next exclusive upper bound for sequential backwards fallback.
    pub next_end: u64,
    /// Number of probe `Request::Messages` already sent.
    pub probes_sent: u8,
    /// Single candidate `seq` to retry `[seq, seq + 1)` if a page was byte-truncated before it.
    pub force_single: Option<u64>,
}

pub struct SessionView {
    pub info: SessionInfo,
    /// Contiguous loaded window `[loaded_start .. loaded_end())`.
    pub messages: Vec<Message>,
    /// 0-based sequence index of `messages[0]` on the server.
    pub loaded_start: u64,
    /// Parallel to `messages`: bumped on every change (render cache key).
    pub versions: Vec<u64>,
    index: HashMap<String, usize>,
    pub permissions: Vec<PermissionRequest>,
    pub questions: Vec<QuestionRequest>,
    /// Snapshot received.
    pub loaded: bool,
    /// When the session last became non-idle (client clock). Fallback for backends that don't
    /// send `info.busy_since`; resets when the view is recreated.
    pub busy_since: Option<Instant>,
    /// Prompts sent while busy, not yet appended by the server.
    pub queued: Vec<Queued>,
    /// Last `Error` event text (cleared on next prompt).
    pub error: Option<String>,
    pub closed: bool,
    pub chat: ChatState,
    /// Attached as foreground (true) or watch-only.
    pub foreground: bool,
    /// Total message sequence count reported by the server.
    pub total_messages: u64,
    /// Unloaded messages remain before `loaded_start`.
    pub more_before: bool,
    /// An in-flight `Request::Messages` range query: `(history_gen, start_seq, end_seq)`.
    pub range_pending: Option<(u64, usize, usize)>,
    /// Debounced range query waiting to fire: `(fire_at, start_seq, end_seq)`.
    pub range_due: Option<(Instant, usize, usize)>,
    /// Stopped asking for ranges after an error until the next snapshot or reset.
    pub range_halted: bool,
    /// Set when head messages are trimmed outside follow mode so scroll anchor re-syncs.
    pub needs_anchor_restore: bool,
    /// Pending jump target (0-based sequence) to scroll to after the next layout pass.
    pub pending_jump_seq: Option<u64>,
    /// Metadata for older messages before `loaded_start` (from `Snapshot.layout_metas` / `Reset`).
    pub older_meta: Vec<MessageLayoutMeta>,
    /// Pending semantic jump target resolved once the snapshot/window is ready.
    pub pending_jump_target: Option<JumpTarget>,
    /// Active backwards/candidate probe state for locating an older jump target.
    pub jump_probe: Option<JumpProbeState>,
    /// Bumped whenever the message window is replaced; stale page responses are dropped.
    pub history_gen: u64,
    /// Client-side resident message window size (`0` = unlimited / no eviction).
    pub message_window_size: usize,
    pub compaction_stream: CompactionStreamState,
    /// IDs of off-window `SessionEvent::Message` updates received while viewing older history,
    /// so repeated updates to the same streaming message only increment `total_messages` once.
    off_window_ids: HashSet<String>,
    /// 0-based server sequence index of the last compaction message (`Role::User && Compaction`).
    pub last_compaction_seq: Option<u64>,
}

impl SessionView {
    pub fn new(info: SessionInfo, foreground: bool) -> Self {
        let busy = !info.status.is_idle();
        SessionView {
            info,
            messages: Vec::new(),
            loaded_start: 0,
            versions: Vec::new(),
            index: HashMap::new(),
            permissions: Vec::new(),
            questions: Vec::new(),
            loaded: false,
            busy_since: busy.then(Instant::now),
            queued: Vec::new(),
            error: None,
            closed: false,
            chat: ChatState::default(),
            foreground,
            total_messages: 0,
            more_before: false,
            range_pending: None,
            range_due: None,
            range_halted: false,
            needs_anchor_restore: false,
            pending_jump_seq: None,
            older_meta: Vec::new(),
            pending_jump_target: None,
            jump_probe: None,
            history_gen: 0,
            message_window_size: DEFAULT_MESSAGE_WINDOW_SIZE,
            compaction_stream: CompactionStreamState::default(),
            off_window_ids: HashSet::new(),
            last_compaction_seq: None,
        }
    }

    pub fn with_message_window_size(mut self, size: usize) -> Self {
        self.message_window_size = size;
        self
    }

    pub fn set_message_window_size(&mut self, size: usize) {
        self.message_window_size = size;
    }

    pub fn is_window_unlimited(&self) -> bool {
        self.message_window_size == 0
    }

    pub const fn page_size_for(size: usize) -> usize {
        if size == 0 {
            DEFAULT_PAGE_SIZE
        } else if size > ref_proto::PAGE_MAX {
            ref_proto::PAGE_MAX
        } else {
            size
        }
    }

    pub const fn effective_window_size_for(size: usize) -> usize {
        if size == 0 { 0 } else { size.saturating_mul(2) }
    }

    pub fn page_size(&self) -> usize {
        Self::page_size_for(self.message_window_size)
    }

    pub fn effective_window_size(&self) -> usize {
        Self::effective_window_size_for(self.message_window_size)
    }

    pub fn loaded_end(&self) -> u64 {
        self.loaded_start + self.messages.len() as u64
    }

    pub fn has_newer(&self) -> bool {
        self.loaded_end() < self.total_messages
    }

    /// Bottom-most visible 1-based message index and total message count for the status bar.
    pub fn visible_message_pos(&self) -> Option<(u64, u64)> {
        if self.total_messages == 0 || self.messages.is_empty() {
            return None;
        }
        let (_, vis_end) = self.chat.visible_seq_range?;
        let cur = (vis_end as u64).clamp(1, self.total_messages);
        Some((cur, self.total_messages))
    }

    pub fn is_busy(&self) -> bool {
        !self.info.status.is_idle()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    pub fn message_at(&self, index: usize) -> Option<&Message> {
        self.messages.get(index)
    }

    pub fn message_at_mut(&mut self, index: usize) -> Option<&mut Message> {
        self.messages.get_mut(index)
    }

    pub fn last_message(&self) -> Option<&Message> {
        self.messages.last()
    }

    pub fn materialized_iter(&self) -> impl DoubleEndedIterator<Item = &Message> {
        self.messages.iter()
    }

    pub fn resident_count(&self) -> usize {
        self.messages.len()
    }

    /// How long the current run has been going (ms), if busy.
    pub fn busy_ms(&self, now: i64) -> Option<i64> {
        if !self.is_busy() {
            return None;
        }
        busy_ms(&self.info, now).or_else(|| self.busy_since.map(|s| s.elapsed().as_millis() as i64))
    }

    fn reindex(&mut self) {
        self.index.clear();
        for (i, m) in self.messages.iter().enumerate() {
            self.index.insert(m.id.clone(), i);
        }
        if !self.has_newer() {
            self.off_window_ids.clear();
        } else if !self.off_window_ids.is_empty() {
            self.off_window_ids
                .retain(|id| !self.index.contains_key(id));
        }
    }

    fn advance_last_compaction(&mut self, seq: u64) {
        self.last_compaction_seq = Some(self.last_compaction_seq.map_or(seq, |prev| prev.max(seq)));
    }

    pub fn load_snapshot(&mut self, snap: SessionSnapshot) {
        self.compaction_stream.clear();
        self.set_info(snap.info);
        self.set_queued(snap.queued);
        self.older_meta = snap.layout_metas;
        self.set_window(
            snap.messages,
            snap.more_before,
            snap.total_messages,
            snap.start_seq,
            snap.last_compaction_seq,
        );
        self.permissions = snap.pending_permissions;
        self.questions = snap.pending_questions;
        self.loaded = true;
        self.closed = false;
    }

    pub fn set_window(
        &mut self,
        msgs: Vec<Message>,
        _more_before: bool,
        total_messages: u64,
        start_seq: u64,
        last_compaction_seq: Option<u64>,
    ) {
        self.messages = msgs;
        self.loaded_start = start_seq;
        self.versions = self.messages.iter().map(|_| next_version()).collect();
        self.total_messages = total_messages.max(self.loaded_end());
        self.more_before = self.loaded_start > 0;
        self.range_pending = None;
        self.range_due = None;
        self.range_halted = false;
        self.needs_anchor_restore = false;
        self.pending_jump_seq = None;
        self.jump_probe = None;
        self.history_gen += 1;
        self.off_window_ids.clear();
        let scanned = scan_last_compaction(self.loaded_start, &self.messages);
        self.last_compaction_seq = match (last_compaction_seq, scanned) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        self.reindex();
        self.drop_matched_queued();
    }

    /// Replaces the current resident window (used on `/jump` or returning to latest).
    pub fn replace_range(&mut self, msgs: Vec<Message>, start_seq: u64) {
        self.messages = msgs;
        self.loaded_start = start_seq;
        self.versions = self.messages.iter().map(|_| next_version()).collect();
        self.total_messages = self.total_messages.max(self.loaded_end());
        self.more_before = self.loaded_start > 0;
        self.range_pending = None;
        self.range_due = None;
        self.range_halted = false;
        self.needs_anchor_restore = false;
        self.pending_jump_seq = None;
        self.jump_probe = None;
        self.history_gen += 1;
        self.chat.sel = None;
        self.chat.last_total = 0;
        self.chat.new_below = false;
        self.chat.new_rows = 0;
        if let Some(seq) = scan_last_compaction(self.loaded_start, &self.messages) {
            self.advance_last_compaction(seq);
        }
        self.reindex();
        self.drop_matched_queued();
    }

    /// Prepends an older page at `start_seq`, evicting excess from the tail with hysteresis
    /// (exempting live/unfinished messages).
    pub fn prepend_page(&mut self, mut msgs: Vec<Message>, start_seq: u64) -> bool {
        if msgs.is_empty() {
            self.more_before = self.loaded_start > 0;
            return false;
        }
        if self.messages.is_empty() {
            self.replace_range(msgs, start_seq);
            return true;
        }
        if start_seq >= self.loaded_start {
            self.more_before = self.loaded_start > 0;
            return false;
        }
        let expected_end = start_seq + msgs.len() as u64;
        if expected_end > self.loaded_start {
            msgs.truncate((self.loaded_start - start_seq) as usize);
        } else if expected_end < self.loaded_start {
            // Non-contiguous gap: reset window cleanly instead of introducing a hole.
            self.replace_range(msgs, start_seq);
            return true;
        }
        let added = msgs.len();
        if added == 0 {
            return false;
        }
        if let Some(seq) = scan_last_compaction(start_seq, &msgs) {
            self.advance_last_compaction(seq);
        }
        let mut new_msgs = msgs;
        new_msgs.append(&mut self.messages);
        self.messages = new_msgs;

        let mut new_vers: Vec<u64> = (0..added).map(|_| next_version()).collect();
        new_vers.append(&mut self.versions);
        self.versions = new_vers;
        self.loaded_start = start_seq;

        let eff = self.effective_window_size();
        if eff > 0 && self.messages.len() > eff {
            let excess = self.messages.len() - eff;
            let max_drop = excess.min(self.messages.len().saturating_sub(added));
            for _ in 0..max_drop {
                if self.messages.last().is_some_and(message_live) {
                    break;
                }
                self.messages.pop();
                self.versions.pop();
            }
        }
        self.more_before = self.loaded_start > 0;
        self.chat.last_total = 0;
        self.reindex();
        self.drop_matched_queued();
        true
    }

    /// Appends a newer page at `start_seq`, evicting excess from the head with hysteresis
    /// (exempting live/unfinished messages). Returns the number of head messages trimmed.
    pub fn append_page(&mut self, mut msgs: Vec<Message>, start_seq: u64) -> usize {
        if msgs.is_empty() {
            return 0;
        }
        if self.messages.is_empty() {
            self.replace_range(msgs, start_seq);
            return 0;
        }
        let cur_end = self.loaded_end();
        if start_seq < cur_end {
            let skip = (cur_end - start_seq) as usize;
            if skip >= msgs.len() {
                return 0;
            }
            msgs.drain(..skip);
        } else if start_seq > cur_end {
            self.replace_range(msgs, start_seq);
            return 0;
        }
        let added = msgs.len();
        if let Some(seq) = scan_last_compaction(cur_end, &msgs) {
            self.advance_last_compaction(seq);
        }
        self.versions.extend((0..added).map(|_| next_version()));
        self.messages.extend(msgs);
        self.total_messages = self.total_messages.max(self.loaded_end());

        let mut dropped = 0usize;
        let eff = self.effective_window_size();
        if eff > 0 && self.messages.len() > eff {
            let excess = self.messages.len() - eff;
            let max_drop = excess.min(self.messages.len().saturating_sub(added));
            while dropped < max_drop {
                if self.messages.get(dropped).is_some_and(message_live) {
                    break;
                }
                dropped += 1;
            }
            if dropped > 0 {
                self.messages.drain(..dropped);
                self.versions.drain(..dropped);
                self.loaded_start += dropped as u64;
                self.needs_anchor_restore = true;
            }
        }
        self.more_before = self.loaded_start > 0;
        self.chat.last_total = 0;
        self.reindex();
        self.drop_matched_queued();
        dropped
    }

    /// Trims head messages so at most `keep_tail` remain (used when backgrounding/leaving a view).
    pub fn trim_to_tail(&mut self, keep_tail: usize) {
        if self.message_window_size == 0 || keep_tail == 0 {
            return;
        }
        let cutoff = self.messages.len().saturating_sub(keep_tail);
        if cutoff == 0 {
            return;
        }
        let mut drop_n = 0usize;
        while drop_n < cutoff {
            if self.messages.get(drop_n).is_some_and(message_live) {
                break;
            }
            drop_n += 1;
        }
        if drop_n == 0 {
            return;
        }
        self.messages.drain(..drop_n);
        self.versions.drain(..drop_n);
        self.loaded_start += drop_n as u64;
        self.more_before = self.loaded_start > 0;
        self.chat.last_total = 0;
        if !self.chat.follow {
            self.needs_anchor_restore = true;
        }
        self.reindex();
    }

    /// Computes `(start_seq, end_seq, is_older)` for viewport-driven page loading, if needed.
    pub fn desired_page_range(&self) -> Option<(usize, usize, bool)> {
        if !self.loaded
            || self.range_halted
            || self.range_pending.is_some()
            || self.messages.is_empty()
        {
            return None;
        }
        let h = self.chat.area.height as usize;
        if h == 0 {
            return None;
        }
        let page = self.page_size();
        if self.loaded_start > 0 && !self.chat.follow && self.chat.top() <= h {
            let end = self.loaded_start as usize;
            let start = end.saturating_sub(page);
            return (start < end).then_some((start, end, true));
        }
        if self.has_newer() {
            let max_scroll = self.chat.max_scroll().round().max(0.0) as usize;
            if self.chat.follow || self.chat.top() + h >= max_scroll {
                let start = self.loaded_end() as usize;
                let end = (start + page).min(self.total_messages as usize);
                return (start < end).then_some((start, end, false));
            }
        }
        None
    }
    pub fn set_info(&mut self, info: SessionInfo) {
        let was_idle = self.info.status.is_idle();
        let idle = info.status.is_idle();
        if was_idle && !idle {
            self.busy_since = Some(Instant::now());
        } else if idle {
            self.busy_since = None;
        } else if self.busy_since.is_none() {
            self.busy_since = Some(Instant::now());
        }
        self.info = info;
        if idle {
            self.compaction_stream.clear();
        }
    }

    /// Local index of a message by id within `self.messages`.
    pub fn find(&self, id: &str) -> Option<usize> {
        self.index
            .get(id)
            .copied()
            .filter(|&i| i < self.messages.len())
    }

    fn touch(&mut self, i: usize) {
        if let Some(v) = self.versions.get_mut(i) {
            *v = next_version();
        }
    }

    /// Applies an event. Returns true if anything visible changed.
    pub fn apply(&mut self, ev: SessionEvent) -> bool {
        match ev {
            SessionEvent::Info { info } => {
                self.set_info(info);
            }
            SessionEvent::Message { message } => {
                if message.source == MessageSource::Compaction
                    && !matches!(self.info.status, SessionStatus::Compacting)
                {
                    self.compaction_stream.clear();
                }
                let compaction = is_compaction(&message);
                if let Some(i) = self.find(&message.id) {
                    let seq = self.loaded_start + i as u64;
                    self.messages[i] = message;
                    self.touch(i);
                    if compaction {
                        self.advance_last_compaction(seq);
                    }
                } else if self.loaded_end() == self.total_messages {
                    let seq = self.loaded_end();
                    self.off_window_ids.remove(&message.id);
                    self.index.insert(message.id.clone(), self.messages.len());
                    self.messages.push(message);
                    self.versions.push(next_version());
                    self.total_messages += 1;
                    if compaction {
                        self.advance_last_compaction(seq);
                    }
                    let eff = self.effective_window_size();
                    if self.chat.follow && eff > 0 && self.messages.len() > eff {
                        self.trim_to_tail(eff);
                    }
                } else {
                    // Viewing older history: track new arrival count without breaking window contiguity.
                    if self.off_window_ids.insert(message.id) {
                        self.total_messages += 1;
                        if compaction {
                            self.advance_last_compaction(self.total_messages - 1);
                        }
                    }
                    if !self.chat.follow {
                        self.chat.new_below = true;
                    }
                }
                self.drop_matched_queued();
            }
            SessionEvent::Part {
                message_id,
                index,
                part,
            } => {
                let Some(i) = self.find(&message_id) else {
                    return false;
                };
                let Some(msg) = self.message_at_mut(i) else {
                    return false;
                };
                let parts = &mut msg.parts;
                if index < parts.len() {
                    parts[index] = part;
                } else {
                    // Gaps should not happen; append to keep order robust.
                    parts.push(part);
                }
                self.touch(i);
            }
            SessionEvent::Delta {
                message_id,
                index,
                delta,
            } => {
                let Some(i) = self.find(&message_id) else {
                    return false;
                };
                let Some(msg) = self.message_at_mut(i) else {
                    return false;
                };
                apply_delta(&mut msg.parts, index, delta);
                self.touch(i);
            }
            SessionEvent::Removed { message_id } => {
                if let Some(i) = self.find(&message_id) {
                    let removed_seq = self.loaded_start + i as u64;
                    self.messages.remove(i);
                    self.versions.remove(i);
                    self.index.remove(&message_id);
                    for (j, m) in self.messages.iter().enumerate().skip(i) {
                        if let Some(idx) = self.index.get_mut(&m.id) {
                            *idx = j;
                        }
                    }
                    self.total_messages = self.total_messages.saturating_sub(1);
                    if let Some(comp_seq) = self.last_compaction_seq {
                        if comp_seq == removed_seq {
                            self.last_compaction_seq =
                                scan_last_compaction(self.loaded_start, &self.messages);
                        } else if comp_seq > removed_seq {
                            self.last_compaction_seq = Some(comp_seq - 1);
                        }
                    }
                } else {
                    self.off_window_ids.remove(&message_id);
                    self.total_messages =
                        self.total_messages.saturating_sub(1).max(self.loaded_end());
                }
            }
            SessionEvent::Reset {
                messages,
                more_before,
                total_messages,
                start_seq,
                layout_metas,
                last_compaction_seq,
            } => {
                self.older_meta = layout_metas;
                self.set_window(
                    messages,
                    more_before,
                    total_messages,
                    start_seq,
                    last_compaction_seq,
                );
                self.compaction_stream.clear();
            }
            SessionEvent::Permission { request } => {
                if !self
                    .permissions
                    .iter()
                    .any(|p| p.call_id == request.call_id)
                {
                    self.permissions.push(request);
                }
            }
            SessionEvent::PermissionResolved { call_id } => {
                self.permissions.retain(|p| p.call_id != call_id);
            }
            SessionEvent::Question { request } => {
                if !self.questions.iter().any(|q| q.call_id == request.call_id) {
                    self.questions.push(request);
                }
            }
            SessionEvent::QuestionResolved { call_id } => {
                self.questions.retain(|q| q.call_id != call_id);
            }
            SessionEvent::Queue { messages } => {
                self.set_queued(messages);
            }
            SessionEvent::Error { text } => {
                self.error = Some(text);
            }
            SessionEvent::CompactionStream {
                reset,
                text_delta,
                reasoning_delta,
                model,
                note,
                done,
            } => {
                if done {
                    self.compaction_stream.clear();
                } else {
                    self.compaction_stream.active = true;
                    if reset {
                        self.compaction_stream.text.clear();
                        self.compaction_stream.reasoning.clear();
                        self.compaction_stream.model = model;
                        self.compaction_stream.note = note;
                    } else {
                        if let Some(m) = model {
                            self.compaction_stream.model = Some(m);
                        }
                        if let Some(n) = note {
                            self.compaction_stream.note = Some(n);
                        }
                    }
                    self.compaction_stream.text.push_str(&text_delta);
                    self.compaction_stream.reasoning.push_str(&reasoning_delta);
                }
            }
            SessionEvent::Closed => {
                self.closed = true;
                self.compaction_stream.clear();
                self.info.live = false;
            }
        }
        true
    }

    /// Removes queued prompts that the server has now appended as user messages: by id, or by
    /// text while the id is still unknown (the `Prompt` response hasn't arrived yet).
    fn drop_matched_queued(&mut self) {
        if self.queued.is_empty() {
            return;
        }
        let tail: Vec<String> = self
            .messages
            .iter()
            .rev()
            .take(QUEUED_MATCH_WINDOW)
            .map(|m| m.raw_text().trim().to_string())
            .collect();
        let index = &self.index;
        self.queued.retain(|q| match &q.id {
            Some(id) => !index.contains_key(id),
            None => !tail.iter().any(|t| t == q.text.trim()),
        });
    }

    /// Queued rows from the server's queue (snapshot or `Queue` event), in queue order.
    fn set_queued(&mut self, queue: Vec<Message>) {
        let mut old = std::mem::take(&mut self.queued);
        for m in queue {
            let mine = || {
                old.iter().position(|q| {
                    q.id.is_none()
                        && m.source == MessageSource::Human
                        && q.text.trim() == m.raw_text().trim()
                })
            };
            let q = match old
                .iter()
                .position(|q| q.id.as_deref() == Some(m.id.as_str()))
                .or_else(mine)
            {
                Some(i) => {
                    let mut q = old.remove(i);
                    q.id = Some(m.id.clone());
                    q
                }
                None => Queued::from_message(&m),
            };
            self.queued.push(q);
        }
        self.queued
            .extend(old.into_iter().filter(|q| q.id.is_none()));
    }

    pub fn queued_mut(&mut self, key: u64) -> Option<&mut Queued> {
        self.queued.iter_mut().find(|q| q.key == key)
    }

    /// Context usage percentage (0..=100+), if known.
    pub fn context_pct(&self) -> Option<u64> {
        let c = self.info.context;
        (c.max > 0).then(|| c.used * 100 / c.max)
    }

    /// Whether anything in the transcript is animating (streaming, running tools).
    pub fn animating(&self) -> bool {
        self.is_busy() || self.compaction_stream.active
    }
}

/// Working time of a session from the server's run start (`info.busy_since`), if busy.
pub fn busy_ms(info: &SessionInfo, now: i64) -> Option<i64> {
    if info.status.is_idle() {
        return None;
    }
    info.busy_since.map(|t| (now - t).max(0))
}

/// Assistant message still in progress (no end time) or with non-final tools.
pub fn message_live(m: &Message) -> bool {
    if m.role != Role::Assistant {
        return false;
    }
    if m.time_end.is_none() && m.error.is_none() {
        return true;
    }
    m.parts
        .iter()
        .any(|p| matches!(p, Part::Tool { state, .. } if !state.is_final()))
}

fn is_compaction(m: &Message) -> bool {
    m.role == Role::User && m.source == MessageSource::Compaction
}

fn scan_last_compaction(loaded_start: u64, messages: &[Message]) -> Option<u64> {
    messages
        .iter()
        .rposition(is_compaction)
        .map(|i| loaded_start + i as u64)
}

#[cfg(test)]
mod tests {
    use ref_proto::Delta;

    use super::*;

    fn info() -> SessionInfo {
        SessionInfo {
            name: "n".into(),
            agent: "build".into(),
            attached: 1,
            pinned_at: None,
            ..crate::util::placeholder_info("s", "/")
        }
    }

    fn msg(id: &str, role: Role) -> Message {
        Message {
            id: id.into(),
            role,
            time: 0,
            time_end: None,
            source: MessageSource::Human,
            parts: vec![],
            model: None,
            agent: None,
            usage: None,
            error: None,
            goal_context: None,
        }
    }

    #[test]
    fn deltas_and_parts() {
        let mut v = SessionView::new(info(), true);
        v.apply(SessionEvent::Message {
            message: msg("a", Role::Assistant),
        });
        v.apply(SessionEvent::Delta {
            message_id: "a".into(),
            index: 0,
            delta: Delta::Reasoning { text: "hm".into() },
        });
        v.apply(SessionEvent::Delta {
            message_id: "a".into(),
            index: 0,
            delta: Delta::Reasoning { text: "m".into() },
        });
        v.apply(SessionEvent::Part {
            message_id: "a".into(),
            index: 1,
            part: Part::Text {
                text: "Hi".into(),
                time: 1,
            },
        });
        v.apply(SessionEvent::Delta {
            message_id: "a".into(),
            index: 1,
            delta: Delta::Text {
                text: " there".into(),
            },
        });
        v.apply(SessionEvent::Delta {
            message_id: "a".into(),
            index: 2,
            delta: Delta::ToolInput {
                text: r#"{"purpose": "Run te"#.into(),
            },
        });
        let m = v.message_at(0).unwrap();
        assert!(matches!(&m.parts[0], Part::Reasoning { text, .. } if text == "hmm"));
        assert_eq!(m.raw_text(), "Hi there");
        assert!(matches!(&m.parts[2], Part::Tool { purpose, .. } if purpose == "Run te"));
        // Unknown message: ignored, no panic.
        assert!(!v.apply(SessionEvent::Delta {
            message_id: "zz".into(),
            index: 5,
            delta: Delta::Text { text: "x".into() }
        }));
        v.apply(SessionEvent::Removed {
            message_id: "a".into(),
        });
        assert!(v.is_empty() && v.find("a").is_none());
    }

    #[test]
    fn queued_matching() {
        let mut v = SessionView::new(info(), true);
        v.queued.push(Queued::new("do it".into(), vec![]));
        let mut m = msg("u", Role::User);
        m.parts.push(Part::Text {
            text: "do it".into(),
            time: 0,
        });
        v.apply(SessionEvent::Message { message: m });
        assert!(v.queued.is_empty());
        // With a known id only that message counts, not one with the same text.
        let mut q = Queued::new("again".into(), vec![]);
        q.id = Some("u3".into());
        v.queued.push(q);
        let mut m = msg("u2", Role::User);
        m.parts.push(Part::Text {
            text: "again".into(),
            time: 0,
        });
        v.apply(SessionEvent::Message { message: m });
        assert_eq!(v.queued.len(), 1);
        let mut m = msg("u3", Role::User);
        m.parts.push(Part::Text {
            text: "again".into(),
            time: 0,
        });
        v.apply(SessionEvent::Message { message: m });
        assert!(v.queued.is_empty());
    }

    #[test]
    fn snapshot_restores_queued_rows() {
        let mut v = SessionView::new(info(), true);
        let mut pending = Queued::new("waiting for id".into(), vec![]);
        pending.key = 1;
        let mut kept = Queued::new("kept".into(), vec![]);
        kept.id = Some("q1".into());
        kept.removing = true;
        let mut gone = Queued::new("gone".into(), vec![]);
        gone.id = Some("q0".into());
        v.queued = vec![gone, pending, kept.clone()];
        let mut q2 = msg("q2", Role::User);
        q2.parts.push(Part::Text {
            text: "from snapshot".into(),
            time: 0,
        });
        q2.parts.push(Part::Image {
            image: ImageData {
                mime: "image/png".into(),
                data: "x".into(),
                ..Default::default()
            },
            name: None,
        });
        let mut q1 = msg("q1", Role::User);
        q1.parts.push(Part::Text {
            text: "kept".into(),
            time: 0,
        });
        v.load_snapshot(SessionSnapshot {
            info: info(),
            messages: vec![],
            more_before: false,
            total_messages: 0,
            start_seq: 0,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![q2, q1],
        });
        let rows: Vec<(Option<&str>, &str, usize)> = v
            .queued
            .iter()
            .map(|q| (q.id.as_deref(), q.text.as_str(), q.images.len()))
            .collect();
        assert_eq!(
            rows,
            [
                (Some("q2"), "from snapshot", 1),
                (Some("q1"), "kept", 0),
                (None, "waiting for id", 0)
            ]
        );
        assert!(
            v.queued[1].removing && v.queued[1].key == kept.key,
            "existing row state kept"
        );
    }

    #[test]
    fn page_size_and_effective_window_size_rules() {
        let mut v = SessionView::new(info(), true);
        assert_eq!(v.message_window_size, DEFAULT_MESSAGE_WINDOW_SIZE);
        assert_eq!(v.page_size(), 50);
        assert_eq!(v.effective_window_size(), 100);

        v.set_message_window_size(80);
        assert_eq!(v.page_size(), 80);
        assert_eq!(v.effective_window_size(), 160);

        v.set_message_window_size(0);
        assert!(v.is_window_unlimited());
        assert_eq!(v.page_size(), 100);
        assert_eq!(v.effective_window_size(), 0);

        v.set_message_window_size(2500);
        assert_eq!(v.page_size(), ref_proto::PAGE_MAX);
        assert_eq!(v.effective_window_size(), 5000);
    }

    #[test]
    fn prepend_and_append_page_hysteresis_and_live_exemption() {
        let mut v = SessionView::new(info(), true).with_message_window_size(50);
        // page_size = 50, effective_window_size = 100.
        let make = |range: std::ops::Range<usize>| -> Vec<Message> {
            range.map(|i| msg(&format!("m{i}"), Role::User)).collect()
        };
        v.load_snapshot(SessionSnapshot {
            info: info(),
            messages: make(150..200),
            more_before: true,
            total_messages: 200,
            start_seq: 150,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        });
        assert_eq!(v.loaded_start, 150);
        assert_eq!(v.loaded_end(), 200);
        assert!(!v.has_newer());

        // First prepend -> 100 resident (<= effective 100): no eviction!
        assert!(v.prepend_page(make(100..150), 100));
        assert_eq!(v.loaded_start, 100);
        assert_eq!(v.loaded_end(), 200);
        assert_eq!(v.resident_count(), 100);

        // Second prepend -> 150 > effective 100: trims 50 from tail, keeping [50..150).
        assert!(v.prepend_page(make(50..100), 50));
        assert_eq!(v.loaded_start, 50);
        assert_eq!(v.loaded_end(), 150);
        assert_eq!(v.resident_count(), 100);
        assert!(v.has_newer());
        assert!(v.more_before);

        // Append back -> 150 > effective 100: trims 50 from head, returning dropped=50.
        let dropped = v.append_page(make(150..200), 150);
        assert_eq!(dropped, 50);
        assert_eq!(v.loaded_start, 100);
        assert_eq!(v.loaded_end(), 200);
        assert_eq!(v.resident_count(), 100);
        assert!(!v.has_newer());

        // Live (unfinished) tail message is exempted from tail eviction on prepend.
        let mut live_v = SessionView::new(info(), true).with_message_window_size(50);
        let mut msgs = make(100..139);
        msgs.push(msg("live139", Role::Assistant)); // time_end = None => message_live = true
        msgs.extend(make(140..150));
        live_v.load_snapshot(SessionSnapshot {
            info: info(),
            messages: msgs,
            more_before: true,
            total_messages: 150,
            start_seq: 100,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        });
        assert!(live_v.prepend_page(make(50..100), 50));
        assert_eq!(live_v.resident_count(), 100);
        // Second prepend pushes resident count to 150 (> effective 100): evicts 10 completed
        // messages [140..150) from the tail and stops at `live139`.
        assert!(live_v.prepend_page(make(0..50), 0));
        assert!(live_v.find("live139").is_some(), "live message exempted");
        assert!(
            live_v.find("m140").is_none(),
            "completed tail messages evicted"
        );
        assert_eq!(live_v.resident_count(), 140);
        assert_eq!(live_v.loaded_start, 0);
        assert_eq!(live_v.loaded_end(), 140);
        // Unlimited window (0) skips eviction and trim_to_tail.
        let mut unlim = SessionView::new(info(), true).with_message_window_size(0);
        unlim.load_snapshot(SessionSnapshot {
            info: info(),
            messages: make(100..200),
            more_before: true,
            total_messages: 200,
            start_seq: 100,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        });
        unlim.prepend_page(make(0..100), 0);
        assert_eq!(unlim.resident_count(), 200);
        unlim.trim_to_tail(50);
        assert_eq!(unlim.resident_count(), 200);
    }

    #[test]
    fn message_and_removed_events_track_window_and_totals() {
        let mut v = SessionView::new(info(), true);
        let make = |range: std::ops::Range<usize>| -> Vec<Message> {
            range.map(|i| msg(&format!("m{i}"), Role::User)).collect()
        };
        v.load_snapshot(SessionSnapshot {
            info: info(),
            messages: make(20..40),
            more_before: true,
            total_messages: 60,
            start_seq: 20,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        });

        // While viewing old history (loaded_end=40 < total=60), new Message only bumps total_messages.
        v.apply(SessionEvent::Message {
            message: msg("m60", Role::User),
        });
        assert_eq!(v.loaded_end(), 40);
        assert_eq!(v.total_messages, 61);
        assert!(v.find("m60").is_none());

        // Removed outside window only decrements total_messages.
        v.apply(SessionEvent::Removed {
            message_id: "m60".into(),
        });
        assert_eq!(v.total_messages, 60);

        // Removed inside window removes message, shifts index, and decrements total_messages.
        v.apply(SessionEvent::Removed {
            message_id: "m20".into(),
        });
        assert_eq!(v.find("m20"), None);
        assert_eq!(v.find("m21"), Some(0));
        assert_eq!(v.total_messages, 59);

        // Jump to tail then receive new Message -> appended directly.
        v.replace_range(make(40..59), 40);
        assert_eq!(v.loaded_end(), 59);
        v.apply(SessionEvent::Message {
            message: msg("m59", Role::User),
        });
        assert_eq!(v.loaded_end(), 60);
        assert_eq!(v.total_messages, 60);
        assert_eq!(v.find("m59"), Some(19));
    }

    #[test]
    fn compaction_stream_lifecycle() {
        let mut v = SessionView::new(info(), true);
        v.apply(SessionEvent::CompactionStream {
            reset: true,
            text_delta: String::new(),
            reasoning_delta: "thinking ".into(),
            model: Some("anthropic/claude-sonnet-4".into()),
            note: Some("Retrying after error".into()),
            done: false,
        });
        assert!(v.compaction_stream.active);
        assert_eq!(
            v.compaction_stream.model.as_deref(),
            Some("anthropic/claude-sonnet-4")
        );
        assert_eq!(
            v.compaction_stream.note.as_deref(),
            Some("Retrying after error")
        );
        assert_eq!(v.compaction_stream.reasoning, "thinking ");
        v.apply(SessionEvent::CompactionStream {
            reset: false,
            text_delta: "summary".into(),
            reasoning_delta: "more".into(),
            model: None,
            note: None,
            done: false,
        });
        assert_eq!(v.compaction_stream.reasoning, "thinking more");
        assert_eq!(v.compaction_stream.text, "summary");
        v.apply(SessionEvent::CompactionStream {
            reset: true,
            text_delta: "fresh".into(),
            reasoning_delta: String::new(),
            model: Some("anthropic/claude-sonnet-4".into()),
            note: None,
            done: false,
        });
        assert_eq!(v.compaction_stream.reasoning, "");
        assert_eq!(v.compaction_stream.text, "fresh");
        assert_eq!(v.compaction_stream.note, None);
        v.apply(SessionEvent::CompactionStream {
            reset: false,
            text_delta: String::new(),
            reasoning_delta: String::new(),
            model: None,
            note: None,
            done: true,
        });
        assert!(!v.compaction_stream.active);
        assert!(v.compaction_stream.text.is_empty());
    }

    #[test]
    fn off_window_message_updates_dedup_and_reset_clears_tracking() {
        let mut v = SessionView::new(info(), true);
        let make = |range: std::ops::Range<usize>| -> Vec<Message> {
            range.map(|i| msg(&format!("m{i}"), Role::User)).collect()
        };
        v.load_snapshot(SessionSnapshot {
            info: info(),
            messages: make(20..40),
            more_before: true,
            total_messages: 60,
            start_seq: 20,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        });

        // Streaming updates to the same off-window message only increment total_messages once.
        for text in ["part 1", "part 2", "final"] {
            let mut m = msg("m60", Role::Assistant);
            m.parts.push(Part::Text {
                text: text.into(),
                time: 1,
            });
            v.apply(SessionEvent::Message { message: m });
        }
        assert_eq!(v.total_messages, 61);
        assert_eq!(v.off_window_ids.len(), 1);

        // Another distinct off-window message increments total_messages once more.
        v.apply(SessionEvent::Message {
            message: msg("m61", Role::User),
        });
        assert_eq!(v.total_messages, 62);

        // Jumping to an earlier range still keeps off-window ids tracked until loaded.
        v.replace_range(make(0..20), 0);
        v.apply(SessionEvent::Message {
            message: msg("m60", Role::Assistant),
        });
        assert_eq!(v.total_messages, 62);

        // Appending up to the live tail brings m60/m61 into window and clears tracking.
        let mut tail = make(40..60);
        tail.push(msg("m60", Role::Assistant));
        tail.push(msg("m61", Role::User));
        v.replace_range(make(20..40), 20);
        v.append_page(tail, 40);
        assert_eq!(v.loaded_end(), 62);
        assert_eq!(v.total_messages, 62);
        assert!(v.off_window_ids.is_empty());

        // Subsequent update to m60 updates in place without changing total_messages.
        v.apply(SessionEvent::Message {
            message: msg("m60", Role::Assistant),
        });
        assert_eq!(v.total_messages, 62);

        // Reset clears off_window_ids even when total_messages exceeds loaded_end.
        v.replace_range(make(0..10), 0);
        v.apply(SessionEvent::Message {
            message: msg("m62", Role::Assistant),
        });
        assert_eq!(v.total_messages, 63);
        assert!(v.off_window_ids.contains("m62"));
        v.apply(SessionEvent::Reset {
            messages: make(0..5),
            more_before: false,
            total_messages: 10,
            start_seq: 0,
            layout_metas: vec![],
            last_compaction_seq: None,
        });
        assert!(v.off_window_ids.is_empty());
        assert_eq!(v.total_messages, 10);
        v.apply(SessionEvent::Message {
            message: msg("m62", Role::Assistant),
        });
        assert_eq!(v.total_messages, 11);
    }

    #[test]
    fn follow_mode_message_arrival_trims_to_effective_window_and_exempts_live() {
        let mut v = SessionView::new(info(), true).with_message_window_size(2);
        // effective_window_size = 4.
        v.chat.follow = true;
        for i in 0..5 {
            v.apply(SessionEvent::Message {
                message: msg(&format!("u{i}"), Role::User),
            });
        }
        assert_eq!(v.resident_count(), 4);
        assert_eq!(v.loaded_start, 1);
        assert_eq!(v.loaded_end(), 5);
        assert_eq!(v.total_messages, 5);
        assert!(v.find("u0").is_none());

        // When not following, new tail messages must not trim history being viewed.
        v.chat.follow = false;
        for i in 5..7 {
            v.apply(SessionEvent::Message {
                message: msg(&format!("u{i}"), Role::User),
            });
        }
        assert_eq!(v.resident_count(), 6);
        assert_eq!(v.loaded_start, 1);

        // Returning to follow with a live message at head stops trimming at the live message.
        let mut lv = SessionView::new(info(), true).with_message_window_size(2);
        lv.chat.follow = true;
        lv.apply(SessionEvent::Message {
            message: msg("u0", Role::User),
        });
        lv.apply(SessionEvent::Message {
            message: msg("live1", Role::Assistant), // time_end = None => live
        });
        for i in 2..6 {
            lv.apply(SessionEvent::Message {
                message: msg(&format!("u{i}"), Role::User),
            });
        }
        // Only u0 before live1 can be trimmed; live1..u5 remain (5 messages).
        assert!(lv.find("u0").is_none());
        assert!(lv.find("live1").is_some());
        assert_eq!(lv.resident_count(), 5);
        assert_eq!(lv.loaded_start, 1);
    }

    fn compaction_msg(id: &str) -> Message {
        let mut m = msg(id, Role::User);
        m.source = MessageSource::Compaction;
        m
    }

    #[test]
    fn last_compaction_seq_tracks_server_fallback_window_and_off_window() {
        let make = |range: std::ops::Range<usize>| -> Vec<Message> {
            range.map(|i| msg(&format!("m{i}"), Role::User)).collect()
        };
        // 1. Server-provided last_compaction_seq before initial window is preserved across jump/prepend/trim.
        let mut v = SessionView::new(info(), true).with_message_window_size(10);
        v.load_snapshot(SessionSnapshot {
            info: info(),
            messages: make(50..60),
            more_before: true,
            total_messages: 60,
            start_seq: 50,
            layout_metas: vec![],
            last_compaction_seq: Some(15),
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        });
        assert_eq!(v.last_compaction_seq, Some(15));
        v.replace_range(make(0..10), 0);
        assert_eq!(v.last_compaction_seq, Some(15));
        v.trim_to_tail(5);
        assert_eq!(v.last_compaction_seq, Some(15));

        // 2. Old server (last_compaction_seq: None): window scan + monotonic advance on live/off-window Message.
        let mut v = SessionView::new(info(), true).with_message_window_size(5); // eff = 10
        let mut init = make(20..25);
        init[2] = compaction_msg("c22");
        v.load_snapshot(SessionSnapshot {
            info: info(),
            messages: init,
            more_before: true,
            total_messages: 30,
            start_seq: 20,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        });
        assert_eq!(v.last_compaction_seq, Some(22));

        // Off-window compaction Message arrives while viewing older history (loaded_end=25 < total=30).
        v.apply(SessionEvent::Message {
            message: compaction_msg("c30"),
        });
        assert_eq!(v.total_messages, 31);
        assert_eq!(v.last_compaction_seq, Some(30));
        // Duplicate update for same off-window id does not bump total_messages again.
        v.apply(SessionEvent::Message {
            message: compaction_msg("c30"),
        });
        assert_eq!(v.total_messages, 31);
        assert_eq!(v.last_compaction_seq, Some(30));

        // Prepending older pages that evict tail messages never clears last_compaction_seq.
        assert!(v.prepend_page(make(15..20), 15)); // 10 resident <= eff 10
        assert!(v.prepend_page(make(10..15), 10)); // 15 > eff 10 -> trims tail [20..25), evicting c22
        assert!(v.find("c22").is_none());
        assert_eq!(v.last_compaction_seq, Some(30));

        // 3. Removed inside window shifts or falls back; Reset clears or replaces.
        let mut r = SessionView::new(info(), true).with_message_window_size(5);
        let mut msgs = make(10..16);
        msgs[1] = compaction_msg("c11");
        msgs[4] = compaction_msg("c14");
        r.load_snapshot(SessionSnapshot {
            info: info(),
            messages: msgs,
            more_before: true,
            total_messages: 16,
            start_seq: 10,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        });
        assert_eq!(r.last_compaction_seq, Some(14));
        // Removing earlier message m12 (seq 12 < 14) shifts compaction seq down by 1.
        r.apply(SessionEvent::Removed {
            message_id: "m12".into(),
        });
        assert_eq!(r.last_compaction_seq, Some(13));
        // Removing the compaction message itself falls back to earlier compaction c11 (seq 11).
        r.apply(SessionEvent::Removed {
            message_id: "c14".into(),
        });
        assert_eq!(r.last_compaction_seq, Some(11));
        // Removing c11 leaves no compaction in window -> None.
        r.apply(SessionEvent::Removed {
            message_id: "c11".into(),
        });
        assert_eq!(r.last_compaction_seq, None);
        // Reset from server updates last_compaction_seq directly (or scans if None).
        r.apply(SessionEvent::Reset {
            messages: make(0..4),
            more_before: false,
            total_messages: 4,
            start_seq: 0,
            layout_metas: vec![],
            last_compaction_seq: Some(2),
        });
        assert_eq!(r.last_compaction_seq, Some(2));
        r.apply(SessionEvent::Reset {
            messages: make(0..4),
            more_before: false,
            total_messages: 4,
            start_seq: 0,
            layout_metas: vec![],
            last_compaction_seq: None,
        });
        assert_eq!(r.last_compaction_seq, None);
    }
}
