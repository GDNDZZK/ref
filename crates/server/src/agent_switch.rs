//! Tells the model when the user switches the agent mid-conversation, so earlier messages
//! (written under another agent's instructions) do not mislead it.
//!
//! The note is a `Reminder` user message, added without a model turn. Quick switches (Tab
//! pressed several times) share one message that always says "from the agent the model last
//! saw", and switching back removes it. A session without a conversation yet (nothing the model
//! has answered or been asked) gets no reminder; only the agent changes.
//!
//! While a run is active the message is not written at once: the model may be reading the
//! history. The switch is only remembered and written by [`deliver`] under the lock that
//! reads the agent for the next request, so the reminder and the new agent take effect
//! together. Undo that removes the reminder resets the memory to the agent of the last
//! remaining assistant message. The memory is not persisted: a reload or a backend restart
//! forgets a switch that was not delivered yet.

use crate::hub::Hub;
use crate::session::{REMINDER_PREFIX, SessionState, same_handoff_message, user_message};
use ref_proto::{Message, MessageSource, Part, Role, SessionEvent, now_ms};
use std::sync::Arc;

/// The last switch the model has not answered yet.
pub struct AgentSwitch {
    /// The agent the model last saw.
    from: String,
    /// The reminder message, once it is part of the conversation.
    message_id: Option<String>,
}

/// Only write_reminder can authorize changing a retained prompt.
pub(crate) struct Rewrite {
    seq: u64,
    before: Message,
    after: Message,
}

impl Rewrite {
    pub(crate) fn permits(edits: &[Self], seq: u64, old: &Message, new: &Message) -> bool {
        // Several switches may precede one enqueue. Require an unbroken chain.
        let mut edits = edits.iter().filter(|edit| edit.seq == seq);
        let Some(first) = edits.next() else {
            return false;
        };
        if old.role != Role::User
            || old.source != MessageSource::Reminder
            || !matches!(old.parts.as_slice(), [Part::Text { .. }])
            || !same_handoff_message(old, &first.before)
        {
            return false;
        }

        let mut current = &first.after;
        for edit in edits {
            if !same_handoff_message(current, &edit.before) {
                return false;
            }
            current = &edit.after;
        }
        same_handoff_message(current, new)
    }
}

fn reminder_text(from: &str, to: &str) -> String {
    format!(
        "{REMINDER_PREFIX} The user switched the agent from {from} to {to}. Your instructions and available tools now come from the {to} agent; where earlier messages conflict with them, follow the {to} agent."
    )
}

/// The remembered switch if it can still be updated: not delivered, or delivered and not yet
/// answered by the model. A delivered one is final while a run is active.
fn take_open(st: &mut SessionState) -> Option<AgentSwitch> {
    let note = st.agent_switch.take()?;
    let Some(id) = &note.message_id else {
        return Some(note);
    };
    let at = st.find_message(id)?;
    if at < st.writable_from()? {
        return None;
    }
    let busy = st.run.is_some();
    let answered = st.messages[at + 1..]
        .iter()
        .any(|m| m.role == Role::Assistant);
    (!busy && !answered).then_some(note)
}

/// True once the model has been given something to answer: a prompt from a person, a peer or
/// a creating session, or it has answered already. Reminders and summaries alone do not count.
fn has_conversation(st: &SessionState) -> bool {
    st.messages.iter().any(|m| match m.role {
        Role::Assistant => true,
        Role::User => matches!(
            m.source,
            MessageSource::Human | MessageSource::Peer { .. } | MessageSource::Spawn { .. }
        ),
    })
}

/// Call with the session lock held, right after the session's agent changed from `old` to
/// `st.info.agent`, so no request can see the new agent without the reminder. The caller
/// persists the session afterwards.
pub fn switched(hub: &Arc<Hub>, st: &mut SessionState, old: &str) {
    if !has_conversation(st) {
        // Nothing the model could be misled by; only the agent changes.
        st.agent_switch = None;
        return;
    }
    let note = take_open(st);
    let seen = note.as_ref().map_or(old, |n| n.from.as_str()).to_string();
    let current = st.info.agent.clone();
    let reminder_id = note.and_then(|n| n.message_id);
    if seen == current {
        // Back to the agent the model knows: nothing to tell.
        if let Some(id) = reminder_id {
            remove_reminder(hub, st, &id);
        }
    } else if st.run.is_some() {
        st.agent_switch = Some(AgentSwitch {
            from: seen,
            message_id: None,
        });
    } else {
        let id = write_reminder(hub, st, reminder_id, &seen);
        st.agent_switch = Some(AgentSwitch {
            from: seen,
            message_id: Some(id),
        });
    }
}

/// Call after messages were removed from the end of the conversation (undo). If the reminder
/// the switch points to is gone, the model's last known agent is the one of the last remaining
/// assistant message; a difference from the current agent is told before the next request.
pub fn truncated(st: &mut SessionState) {
    let Some(note) = &st.agent_switch else { return };
    let gone = note
        .message_id
        .as_deref()
        .is_some_and(|id| st.find_message(id).is_none());
    if !gone {
        return;
    }
    let seen = st
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .and_then(|m| m.agent.clone())
        .filter(|a| *a != st.info.agent);
    st.agent_switch = seen.map(|from| AgentSwitch {
        from,
        message_id: None,
    });
}

/// Writes a switch made during a run into the conversation. Call where the agent for the next
/// request is read, with the same lock held.
pub fn deliver(hub: &Arc<Hub>, st: &mut SessionState) {
    let Some(note) = &st.agent_switch else { return };
    if note.message_id.is_some() {
        return;
    }
    let from = note.from.clone();
    let id = write_reminder(hub, st, None, &from);
    st.agent_switch = Some(AgentSwitch {
        from,
        message_id: Some(id),
    });
}

/// Adds the reminder, or rewrites the one with id `existing`. Returns its id.
fn write_reminder(
    hub: &Arc<Hub>,
    st: &mut SessionState,
    existing: Option<String>,
    from: &str,
) -> String {
    let text = reminder_text(from, &st.info.agent);
    let at = existing.as_deref().and_then(|id| st.find_message(id));
    if let Some(at) = at {
        let message = &mut st.messages[at];
        let before = message.clone();
        message.parts = vec![Part::Text {
            text,
            time: now_ms(),
        }];
        st.text_base.record_switch(Rewrite {
            seq: st.window_start_seq + at as u64,
            before,
            after: message.clone(),
        });
        hub.emit_message(&st.info.id, message);
        return message.id.clone();
    }
    let message = user_message(MessageSource::Reminder, text, vec![]);
    let id = message.id.clone();
    hub.emit_message(&st.info.id, &message);
    st.push_message(message);
    hub.emit_info(st);
    id
}

fn remove_reminder(hub: &Arc<Hub>, st: &mut SessionState, id: &str) {
    let Some(at) = st.find_message(id) else {
        return;
    };
    st.messages.remove(at);
    let message_id = id.to_string();
    hub.emit(&st.info.id, SessionEvent::Removed { message_id });
    hub.emit_info(st);
}

#[test]
fn rewrite_requires_exact_position_and_chain() {
    let b = user_message(MessageSource::Reminder, reminder_text("a", "b"), vec![]);
    let switched = |agent| Message {
        parts: vec![Part::Text {
            text: reminder_text("a", agent),
            time: now_ms(),
        }],
        ..b.clone()
    };
    let c = switched("c");
    let d = switched("d");
    let mut edits = [
        Rewrite {
            seq: 2,
            before: b.clone(),
            after: c.clone(),
        },
        Rewrite {
            seq: 2,
            before: c.clone(),
            after: d.clone(),
        },
    ];
    assert!(Rewrite::permits(&edits, 2, &b, &d));
    assert!(!Rewrite::permits(&[], 2, &b, &d));
    assert!(!Rewrite::permits(&edits, 3, &b, &d));
    assert!(!Rewrite::permits(&edits, 2, &c, &d));
    assert!(!Rewrite::permits(&edits, 2, &b, &switched("e")));
    edits[1].before.time += 1;
    assert!(!Rewrite::permits(&edits, 2, &b, &d));
}
