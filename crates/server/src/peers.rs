//! Cross-session tools (in-process, reliable): list_sessions, send_message, message_status,
//! read_session; spawn tools: create_session, resume_session, close_session.

use crate::hub::{Hub, PeerRecord};
use crate::session::{Session, user_message};
use crate::util::lock;
use ref_llm::ToolDef;
use ref_proto::{
    Message, MessageSource, PEER_COMMAND_INBOX, PEER_COMMAND_NAME, PEER_COMMAND_OUTBOX,
    PEER_COMMAND_PEERS, Part, Role, SessionStatus, ToolState,
};
use ref_tools::ToolOutput;
use serde_json::{Value, json};
use std::sync::Arc;

/// Names of the cross-session tools.
pub(crate) const LIST_SESSIONS: &str = "list_sessions";
pub(crate) const SEND_MESSAGE: &str = "send_message";
pub(crate) const MESSAGE_STATUS: &str = "message_status";
pub(crate) const READ_SESSION: &str = "read_session";
pub(crate) const CREATE_SESSION: &str = "create_session";
pub(crate) const RESUME_SESSION: &str = "resume_session";
pub(crate) const CLOSE_SESSION: &str = "close_session";
/// `Part::Tool.meta` key storing canonical goal file paths bound by a successful spawn/resume call.
const GOAL_FILES_META_KEY: &str = "goal_files";

fn with_bound_goal_files(mut meta: Value, files: Option<Vec<String>>) -> Value {
    if let (Some(obj), Some(files)) = (meta.as_object_mut(), files) {
        obj.insert(GOAL_FILES_META_KEY.into(), json!(files));
    }
    meta
}

/// Returns canonical goal file paths recorded by the server on a completed
/// `create_session` or `resume_session` call.
///
/// Authorization premise: assistant tool parts and their `meta` are written only by the
/// server; no client RPC can create or import them. Re-evaluate if session import is ever added.
pub(crate) fn bound_goal_files(part: &Part) -> Option<Vec<&str>> {
    let Part::Tool {
        name, state, meta, ..
    } = part
    else {
        return None;
    };
    let is_goal_tool = name == CREATE_SESSION || name == RESUME_SESSION;
    if !is_goal_tool || *state != ToolState::Done {
        return None;
    }
    let arr = meta.as_ref()?.get(GOAL_FILES_META_KEY)?.as_array()?;
    Some(arr.iter().filter_map(Value::as_str).collect())
}

/// `list_sessions` paging: default and largest page size.
const LIST_PAGE_SIZE_DEFAULT: u64 = 50;
const LIST_PAGE_SIZE_MAX: u64 = 100;

/// `read_session` paging: default and largest page size.
const PAGE_SIZE_DEFAULT: u64 = 10;
const PAGE_SIZE_MAX: u64 = 50;
/// How many of the latest messages `/peers-inbox` and `/peers-outbox` list.
const LIST_LAST: usize = 20;

/// Largest message `send_message` accepts.
const MAX_MESSAGE_BYTES: usize = 100_000;

/// Lengths (in characters) at which texts are cut: previews of messages, text parts and tool
/// outputs in `read_session`, and session titles in `/peers`.
const PREVIEW_CHARS: usize = 80;
const READ_TEXT_CHARS: usize = 4000;
const READ_TOOL_OUTPUT_CHARS: usize = 300;
const LIST_TITLE_CHARS: usize = 80;

/// How the header line of a message from another session starts (see [`peer_header`]).
pub(crate) const PEER_HEADER_PREFIX: &str = "[Message from session";
/// How the footer line of a message from another session starts.
pub(crate) const PEER_FOOTER_PREFIX: &str = "[Reply with send_message";
/// How the header line of the prompt of a created session starts (see [`spawn_header`]).
pub(crate) const SPAWN_HEADER_PREFIX: &str = "[Session created by";
/// How the line that asks a created session to report back starts.
pub(crate) const REPORT_REMINDER_PREFIX: &str = "[When you finish or get blocked";

/// Header line of a message from session `name`.
pub(crate) fn peer_header(name: &str, id: &str) -> String {
    format!("{PEER_HEADER_PREFIX} \"{name}\" (id {id})]")
}

/// Header line of the prompt of a session created by session `name`.
pub(crate) fn spawn_header(name: &str, id: &str) -> String {
    format!("{SPAWN_HEADER_PREFIX} \"{name}\" (id {id})]")
}

fn def(name: &str, description: &str, params: Value) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        parameters: crate::toolset::with_purpose(&params),
    }
}

pub(crate) fn peer_defs() -> Vec<ToolDef> {
    vec![
        def(
            LIST_SESSIONS,
            "List sessions (name, id, agent, status, foreground/background, cwd, title, creator). Lists live sessions by default.",
            json!({"type": "object", "properties": {
                "history": {"type": "boolean", "description": "Include closed history sessions (newest first; live wins on duplicate id)."},
                "creator": {"type": "string", "description": "Filter by \"user\" or a creator session's name or id."},
                "page": {"type": "integer", "minimum": 1, "description": "1-based page number (default 1)."},
                "page_size": {"type": "integer", "minimum": 1, "maximum": LIST_PAGE_SIZE_MAX,
                    "description": format!("Sessions per page (default {LIST_PAGE_SIZE_DEFAULT}, max {LIST_PAGE_SIZE_MAX}).")}
            }}),
        ),
        def(
            SEND_MESSAGE,
            "Send a plain-text message to another live session (read after its current step if busy); arrives as a user message and the recipient can reply with send_message.",
            json!({"type": "object", "properties": {
                "to": {"type": "string", "description": "Target session name or id (see list_sessions)."},
                "message": {"type": "string", "description": "Plain-text message body."}
            }, "required": ["to", "message"]}),
        ),
        def(
            MESSAGE_STATUS,
            "Check if a sent message is queued, delivered, or read (recipient responded since).",
            json!({"type": "object", "properties": {
                "message_id": {"type": "string", "description": "Message id from send_message."}
            }, "required": ["message_id"]}),
        ),
        def(
            READ_SESSION,
            "Read another session's messages (live or closed history), newest first, paginated. Tool calls are summarized; reasoning is omitted.",
            json!({"type": "object", "properties": {
                "session": {"type": "string", "description": "Session name or id."},
                "page": {"type": "integer", "minimum": 1, "description": "Page number, 1 = newest (default 1)."},
                "page_size": {"type": "integer", "minimum": 1, "maximum": PAGE_SIZE_MAX,
                    "description": format!("Messages per page (default {PAGE_SIZE_DEFAULT}, max {PAGE_SIZE_MAX}).")}
            }, "required": ["session"]}),
        ),
    ]
}

pub(crate) fn spawn_defs() -> Vec<ToolDef> {
    vec![
        def(
            CREATE_SESSION,
            "Spawn a parallel background session running an available agent from the system prompt. With must_report (default true), it must report back via send_message.",
            json!({"type": "object", "properties": {
                "name": {"type": "string", "description": "Peer name (made unique automatically)."},
                "agent": {"type": "string", "description": "Agent to run."},
                "prompt": {"type": "string", "description": "Complete task description (no shared context)."},
                "cwd": {"type": "string", "description": "Working directory (default: yours; relative paths resolve against yours)."},
                "must_report": {"type": "boolean", "description": "Require reporting back via send_message (default true)."},
                "goal_text": {"type": "string", "description": "Optional inline session goal text injected at session start and after each compaction."},
                "goal_files": {"type": "array", "items": {"type": "string"}, "description": "Optional Markdown (.md) or image (PNG/JPEG/GIF/WebP) file paths read fresh from disk and injected with the goal. Relative paths resolve against the calling session's cwd."}
            }, "required": ["name", "agent", "prompt"]}),
        ),
        def(
            CLOSE_SESSION,
            "Stop and close a background session (keeps history). Foreground sessions with an attached user cannot be closed.",
            json!({"type": "object", "properties": {
                "session": {"type": "string", "description": "Session name or id."}
            }, "required": ["session"]}),
        ),
        def(
            RESUME_SESSION,
            "Make a closed history session live again (or return status if already live).",
            json!({"type": "object", "properties": {
                "session": {"type": "string", "description": "Session name or id (see list_sessions with history: true)."},
                "prompt": {"type": "string", "description": "Optional plain-text message to send after resuming."},
                "goal_text": {"type": "string", "description": "Optional inline session goal text to update on the resumed session (takes effect after the next compaction)."},
                "goal_files": {"type": "array", "items": {"type": "string"}, "description": "Optional Markdown (.md) or image (PNG/JPEG/GIF/WebP) file paths to replace the resumed session's goal files. Relative paths resolve against the calling session's cwd."}
            }, "required": ["session"]}),
        ),
    ]
}

fn status_word(s: &SessionStatus) -> &'static str {
    match s {
        SessionStatus::Idle => "idle",
        SessionStatus::Busy => "busy",
        SessionStatus::Running => "running tools",
        SessionStatus::WaitingPermission => "waiting for permission",
        SessionStatus::WaitingQuestion => "waiting for an answer",
        SessionStatus::Retrying { .. } => "retrying",
        SessionStatus::Compacting => "compacting",
    }
}

fn resolve_live(hub: &Hub, q: &str, exclude: Option<&str>) -> Result<Option<Arc<Session>>, String> {
    let q = q.trim();
    if q.is_empty() {
        return Err("Error: session name or id must not be empty.".into());
    }
    let all = hub.sessions();
    let me = |s: &Arc<Session>| Some(s.id.as_str()) == exclude;
    let self_err = || "Error: that is your own session; choose another session.".to_string();
    let accept = |s: &Arc<Session>| {
        if me(s) {
            Err(self_err())
        } else {
            Ok(Some(s.clone()))
        }
    };
    if let Some(s) = all.iter().find(|s| s.id == q) {
        return accept(s);
    }
    let infos: Vec<(Arc<Session>, String)> = all
        .iter()
        .map(|s| (s.clone(), s.lock().info.name.clone()))
        .collect();
    if let Some((s, _)) = infos.iter().find(|(_, n)| n == q) {
        return accept(s);
    }
    let lower = q.to_lowercase();
    let ci: Vec<&(Arc<Session>, String)> = infos
        .iter()
        .filter(|(_, n)| n.to_lowercase() == lower)
        .collect();
    match ci.len() {
        1 => accept(&ci[0].0),
        0 => Ok(None),
        _ => {
            let c: Vec<String> = ci
                .iter()
                .map(|(s, n)| format!("\"{n}\" (id {})", s.id))
                .collect();
            Err(format!(
                "Error: \"{q}\" is ambiguous. Candidates: {}. Use the id.",
                c.join(", ")
            ))
        }
    }
}

/// Resolve a live session by id, exact name, then unique case-insensitive name.
/// `exclude` = caller id (the caller cannot target itself).
pub fn resolve(hub: &Hub, q: &str, exclude: Option<&str>) -> Result<Arc<Session>, String> {
    match resolve_live(hub, q, exclude)? {
        Some(s) => Ok(s),
        None => {
            let names: Vec<String> = hub
                .sessions()
                .into_iter()
                .filter(|s| Some(s.id.as_str()) != exclude)
                .map(|s| format!("\"{}\" (id {})", s.lock().info.name, s.id))
                .collect();
            let list = if names.is_empty() {
                "(none)".to_string()
            } else {
                names.join(", ")
            };
            Err(format!(
                "Error: no live session named \"{}\". Live sessions: {list}",
                q.trim()
            ))
        }
    }
}

fn resolve_history_id(store: &crate::store::Store, q: &str) -> Result<String, String> {
    store.resolve_id(q)
}
fn ok_with_meta(text: String, meta: Value) -> ToolOutput {
    ToolOutput {
        text,
        meta: Some(meta),
        ..Default::default()
    }
}

pub async fn run(hub: &Arc<Hub>, s: &Arc<Session>, name: &str, input: &Value) -> ToolOutput {
    let r = match name {
        LIST_SESSIONS => list_sessions(hub, s, input).await,
        MESSAGE_STATUS => message_status(hub, input),
        READ_SESSION => read_session(hub, s, input).await,
        SEND_MESSAGE | CREATE_SESSION | RESUME_SESSION | CLOSE_SESSION => {
            let edit = match hub.update.session_edit() {
                Ok(edit) => edit,
                Err(e) => return ToolOutput::err(e),
            };
            match name {
                SEND_MESSAGE => send_message(hub, s, input),
                CREATE_SESSION => create_session(hub, s, input).await,
                RESUME_SESSION => resume_session(hub, s, input).await,
                _ => close_session(hub, s, input, &edit).await,
            }
        }
        _ => Err(format!("Unknown tool: {name}")),
    };
    match r {
        Ok(out) => out,
        Err(e) => ToolOutput::err(e),
    }
}

fn str_arg<'a>(input: &'a Value, k: &str) -> Result<&'a str, String> {
    input
        .get(k)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Error: missing required string parameter `{k}`."))
}

async fn list_sessions(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    input: &Value,
) -> Result<ToolOutput, String> {
    let include_history = input
        .get("history")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let creator = input
        .get("creator")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let page = match input.get("page") {
        None | Some(Value::Null) => 1usize,
        Some(v) => {
            let Some(n) = v.as_u64() else {
                return Err("Error: parameter `page` must be an integer >= 1.".into());
            };
            if n < 1 {
                return Err("Error: parameter `page` must be >= 1.".into());
            }
            n as usize
        }
    };
    let page_size = match input.get("page_size") {
        None | Some(Value::Null) => LIST_PAGE_SIZE_DEFAULT as usize,
        Some(v) => {
            let Some(n) = v.as_u64() else {
                return Err(format!(
                    "Error: parameter `page_size` must be an integer between 1 and {LIST_PAGE_SIZE_MAX}."
                ));
            };
            if !(1..=LIST_PAGE_SIZE_MAX).contains(&n) {
                return Err(format!(
                    "Error: parameter `page_size` must be between 1 and {LIST_PAGE_SIZE_MAX}."
                ));
            }
            n as usize
        }
    };

    let live_infos = hub.infos();
    let live_ids: Vec<String> = live_infos.iter().map(|i| i.id.clone()).collect();
    let creator_ids = if let Some(c) = creator.filter(|&c| c != "user") {
        let c_lower = c.to_lowercase();
        let mut ids: Vec<String> = live_infos
            .iter()
            .filter(|i| i.id == c || i.name == c || i.name.to_lowercase() == c_lower)
            .map(|i| i.id.clone())
            .collect();
        let store = hub.store.clone();
        let c_owned = c.to_string();
        let db_ids = tokio::task::spawn_blocking(move || store.ids_by_name(&c_owned))
            .await
            .map_err(|e| format!("resolving creator failed: {e}"))?;
        for id in db_ids {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if !ids.iter().any(|id| id == c) {
            ids.push(c.to_string());
        }
        ids
    } else {
        Vec::new()
    };

    let live_filtered: Vec<ref_proto::SessionInfo> = live_infos
        .iter()
        .filter(|i| match creator {
            None => true,
            Some("user") => i.parent.as_deref().is_none_or(str::is_empty),
            Some(_) => i
                .parent
                .as_deref()
                .is_some_and(|p| creator_ids.contains(&p.to_string())),
        })
        .cloned()
        .collect();

    let live_count = live_filtered.len();
    let hist_count = if include_history {
        let store = hub.store.clone();
        let creator_q = creator.map(str::to_string);
        let creator_ids_q = creator_ids.clone();
        let live_ids_q = live_ids.clone();
        tokio::task::spawn_blocking(move || {
            store.count_excluding(creator_q, creator_ids_q, live_ids_q)
        })
        .await
        .map_err(|e| format!("counting history failed: {e}"))?
    } else {
        0
    };

    let total = live_count + hist_count;
    let pages = total.div_ceil(page_size).max(1);
    if page > pages {
        return Err(format!("Error: page {page} is out of range (1–{pages})."));
    }
    let start = (page - 1) * page_size;
    let end = (start + page_size).min(total);

    let mut page_items: Vec<(ref_proto::SessionInfo, bool)> = Vec::new();
    if start < live_count {
        let live_end = end.min(live_count);
        for i in &live_filtered[start..live_end] {
            page_items.push((i.clone(), true));
        }
    }
    if include_history && end > live_count {
        let hist_offset = start.saturating_sub(live_count);
        let hist_limit = end - start.max(live_count);
        let store = hub.store.clone();
        let creator_q = creator.map(str::to_string);
        let hist_page = tokio::task::spawn_blocking(move || {
            store.page_excluding(creator_q, creator_ids, live_ids, hist_limit, hist_offset)
        })
        .await
        .map_err(|e| format!("listing history failed: {e}"))?;
        for mut i in hist_page {
            i.live = false;
            page_items.push((i, false));
        }
    }

    let mut names: std::collections::HashMap<String, String> =
        live_infos.into_iter().map(|i| (i.id, i.name)).collect();
    let missing_parents: Vec<String> = page_items
        .iter()
        .filter_map(|(i, _)| i.parent.as_deref())
        .filter(|pid| !pid.is_empty() && !names.contains_key(*pid))
        .map(str::to_string)
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    if !missing_parents.is_empty() {
        let store = hub.store.clone();
        let parent_infos = tokio::task::spawn_blocking(move || store.infos(missing_parents))
            .await
            .map_err(|e| format!("loading parent names failed: {e}"))?
            .inspect_err(|e| tracing::warn!("loading the parent sessions failed: {e}"))
            .unwrap_or_default();
        for p in parent_infos {
            names.entry(p.id).or_insert(p.name);
        }
    }

    let mut out = if pages == 1 {
        if include_history {
            format!("{total} session(s) ({live_count} live, {hist_count} history):\n")
        } else {
            format!("{live_count} live session(s):\n")
        }
    } else {
        let counts = if include_history {
            format!("{live_count} live, {hist_count} history")
        } else {
            format!("{live_count} live")
        };
        let page_info = if page < pages {
            format!("page {page}/{pages}, pass page: {} for more", page + 1)
        } else {
            format!("page {page}/{pages}")
        };
        format!(
            "Showing {}–{} of {total} session(s) ({counts}; {page_info}):\n",
            start + 1,
            end
        )
    };
    for (i, is_live) in &page_items {
        let title = preview(&i.title, LIST_TITLE_CHARS);
        if *is_live {
            out.push_str(&format!(
                "- \"{}\" (id {}){} — agent {} — status {} — {} — cwd {} — title \"{}\"",
                i.name,
                i.id,
                if i.id == s.id { " (you)" } else { "" },
                i.agent,
                status_word(&i.status),
                if i.attached > 0 {
                    "foreground"
                } else {
                    "background"
                },
                i.cwd,
                title
            ));
        } else {
            out.push_str(&format!(
                "- \"{}\" (id {}) — agent {} — status closed — history — cwd {} — title \"{}\"",
                i.name, i.id, i.agent, i.cwd, title,
            ));
        }
        if let Some(p) = &i.parent {
            match names.get(p) {
                Some(n) => out.push_str(&format!(" — created by \"{n}\"")),
                None => out.push_str(&format!(" — created by {p}")),
            }
        }
        out.push('\n');
    }
    let me = s.lock().info.name.clone();
    out.push_str(&format!("You are \"{me}\" (id {}).", s.id));
    Ok(ToolOutput::ok(out))
}
fn peer_message(from: &Arc<Session>, text: &str) -> Message {
    let (from_name, from_id) = (from.lock().info.name.clone(), from.id.clone());
    let body = format!(
        "{}\n{text}\n{PEER_FOOTER_PREFIX} to \"{from_id}\" if a reply is needed. Do not reply only to acknowledge.]",
        peer_header(&from_name, &from_id)
    );
    let msg = user_message(
        MessageSource::Peer {
            from_id: from_id.clone(),
            from_name,
            msg_id: String::new(),
        },
        body,
        vec![],
    );
    let mut msg = msg;
    let id = msg.id.clone();
    if let MessageSource::Peer { msg_id, .. } = &mut msg.source {
        *msg_id = id.clone();
    }
    msg
}

/// Exclusive host helper. Both sessions must be current and delivery permitted;
/// this legacy tuple has no rejection value. Tools use `try_deliver` instead.
pub fn deliver(
    hub: &Arc<Hub>,
    from: &Arc<Session>,
    target: &Arc<Session>,
    text: &str,
) -> (String, bool) {
    let msg = peer_message(from, text);
    let id = msg.id.clone();
    let to_name = target.lock().info.name.clone();
    lock(&hub.peer_msgs).insert(
        id.clone(),
        PeerRecord {
            from_id: from.id.clone(),
            to_id: target.id.clone(),
            to_name,
            time: ref_proto::now_ms(),
            preview: preview(text, PREVIEW_CHARS),
        },
    );
    let queued = crate::engine::submit(hub, target, msg);
    (id, queued)
}

struct GoalPlan {
    cfg: Arc<ref_config::Config>,
    agent: String,
    before: Option<ref_proto::SessionGoal>,
    next: Option<ref_proto::SessionGoal>,
}

struct Receipt {
    info: ref_proto::SessionInfo,
    sent: Option<(String, bool)>,
    save_unconfirmed: bool,
}

impl Receipt {
    fn warn(&self, out: &mut String) {
        if self.save_unconfirmed {
            out.push_str(" Accepted, but saving could not be confirmed.");
        }
    }
}

/// The caller holds its edit ticket. No lock on a connection, the registry
/// or the message ledger may be held while acquiring the two sessions.
fn try_deliver(
    hub: &Arc<Hub>,
    from: &Arc<Session>,
    target: &Arc<Session>,
    msg: Option<Message>,
    text: Option<&str>,
    report: bool,
    goal: Option<GoalPlan>,
) -> Result<Receipt, String> {
    const REJECTED: &str = "Message was not accepted.";
    let preview = text.map(|t| preview(t, PREVIEW_CHARS));
    let (mut sender, mut st) = match from.id.cmp(&target.id) {
        std::cmp::Ordering::Less => (Some(from.lock()), target.lock()),
        std::cmp::Ordering::Greater => {
            let target = target.lock();
            (Some(from.lock()), target)
        }
        _ if Arc::ptr_eq(from, target) && msg.is_none() => (None, target.lock()),
        _ => return Err(REJECTED.into()),
    };
    let caller = sender.as_deref().unwrap_or(&st);
    for (session, state) in [(from, caller), (target, &*st)] {
        if crate::api::editable(hub, session, state).is_err()
            || state.handoff_queue.is_some()
            || state.writable_from().is_none()
        {
            return Err(REJECTED.into());
        }
    }
    if let Some(plan) = &goal
        && (st.info.goal != plan.before
            || st.info.agent != plan.agent
            || !Arc::ptr_eq(&plan.cfg, &st.cfg))
    {
        return Err(REJECTED.into());
    }
    let accepted = if let Some(msg) = msg {
        let (MessageSource::Peer {
            from_id, from_name, ..
        }
        | MessageSource::Spawn { from_id, from_name }) = &msg.source
        else {
            return Err(REJECTED.into());
        };
        if *from_id != from.id || *from_name != caller.info.name {
            return Err(REJECTED.into());
        }
        let record = preview.map(|preview| PeerRecord {
            from_id: from.id.clone(),
            to_id: target.id.clone(),
            to_name: st.info.name.clone(),
            time: ref_proto::now_ms(),
            preview,
        });
        let id = msg.id.clone();
        let accepted = crate::engine::submit_peer_locked(hub, target, &mut st, msg, record)?;
        if report && let Some(sender) = &mut sender {
            sender.reported = true;
        }
        Some((id, accepted))
    } else {
        None
    };
    drop(sender);
    let changed = goal.is_some() || accepted.is_some();
    if let Some(plan) = goal {
        st.info.goal = plan.next;
        if st.info.goal.is_some() {
            st.force_persist = true;
        }
        hub.emit_info(&st);
    }
    let sent = accepted.map(|(id, accepted)| {
        let queued = accepted.queued;
        crate::engine::announce_peer_locked(hub, target, &mut st, accepted);
        (id, queued)
    });
    let save_unconfirmed = changed && !crate::ops::persist_locked(hub, target, &st, false);
    Ok(Receipt {
        info: st.info.clone(),
        sent,
        save_unconfirmed,
    })
}

#[cfg(test)]
#[tokio::test]
async fn rejected_peer_does_not_report_or_record() {
    let (hub, a) = crate::ops::tests::fixture(false).await;
    let mut info = a.info();
    info.id = "sender".into();
    let from = Session::new(info, vec![], Default::default(), false, false);
    hub.insert_session(from.clone());
    let send = |target: &Arc<Session>| {
        try_deliver(
            &hub,
            &from,
            target,
            Some(peer_message(&from, "fixture")),
            Some("fixture"),
            true,
            None,
        )
    };
    let owner = hub
        .begin_delete(&a.id)
        .unwrap_or_else(|_| panic!("reserve"));
    assert!(send(&a).is_err());
    drop(owner);
    crate::ops::close_session(&hub, &a).await;
    let b = crate::ops::get_or_load(&hub, &a.id)
        .await
        .unwrap_or_else(|_| panic!("load"));
    assert!(send(&a).is_err());
    assert!(!from.lock().reported && lock(&hub.peer_msgs).is_empty());
    assert!(crate::engine::start_custom_run(&hub, &b, |_, _, _| async {}).is_ok());
    let receipt = send(&b).unwrap_or_else(|_| panic!("send"));
    assert!(matches!(receipt.sent, Some((_, true))) && from.lock().reported);
    assert_eq!(lock(&hub.peer_msgs).len(), 1);
    assert_eq!(b.lock().queue.len(), 1);
    b.lock().queue.clear();
    assert!(crate::engine::wait_idle(&b, crate::ops::SESSION_STOP_WAIT).await);
}

fn send_message(hub: &Arc<Hub>, s: &Arc<Session>, input: &Value) -> Result<ToolOutput, String> {
    let to = str_arg(input, "to")?;
    let text = str_arg(input, "message")?;
    if text.trim().is_empty() {
        return Err("Error: message must not be empty.".into());
    }
    if text.len() > MAX_MESSAGE_BYTES {
        return Err(format!("Error: message exceeds {MAX_MESSAGE_BYTES} bytes."));
    }
    let target = resolve(hub, to, Some(&s.id))?;
    let receipt = try_deliver(
        hub,
        s,
        &target,
        Some(peer_message(s, text)),
        Some(text),
        true,
        None,
    )?;
    let (id, queued) = receipt.sent.as_ref().expect("sent message");
    let name = &receipt.info.name;
    let mut out = format!("Delivered to \"{name}\" ({}). Message id {id}.", target.id);
    if *queued {
        out.push_str(" They are busy; it will be read after their current step.");
    }
    receipt.warn(&mut out);
    Ok(ok_with_meta(
        out,
        json!({ "session_id": target.id, "message_id": id }),
    ))
}

fn message_status(hub: &Arc<Hub>, input: &Value) -> Result<ToolOutput, String> {
    let id = str_arg(input, "message_id")?.trim();
    let rec = lock(&hub.peer_msgs).get(id).cloned();
    let Some(rec) = rec else {
        return Err(format!("Error: unknown message id \"{id}\"."));
    };
    let name = hub
        .session(&rec.to_id)
        .map_or_else(|| rec.to_name.clone(), |t| t.lock().info.name.clone());
    let status = delivery_status(hub, &rec, id);
    Ok(ok_with_meta(
        format!("Message {id} to \"{name}\": {status}."),
        json!({ "session_id": rec.to_id, "message_id": id }),
    ))
}

/// Where a sent message is now, as a phrase (without the final period).
fn delivery_status(hub: &Arc<Hub>, rec: &PeerRecord, id: &str) -> String {
    let Some(t) = hub.session(&rec.to_id) else {
        return "the target session is closed".into();
    };
    let st = t.lock();
    if st.queue.iter().any(|m| m.id == id) {
        return "queued".into();
    }
    let Some(i) = st.find_message(id) else {
        return "delivered (no longer in the recipient's context: compacted or undone)".into();
    };
    let responded = st.messages[i + 1..]
        .iter()
        .any(|m| m.role == Role::Assistant && m.time_end.is_some());
    if responded {
        "read (the recipient has responded since)".into()
    } else {
        "delivered (in context)".into()
    }
}

fn role_label(m: &Message) -> String {
    match (&m.role, &m.source) {
        (Role::Assistant, _) => format!(
            "assistant{}",
            m.agent
                .as_ref()
                .map(|a| format!(" ({a})"))
                .unwrap_or_default()
        ),
        (Role::User, MessageSource::Human) => "user".into(),
        (Role::User, MessageSource::Peer { from_name, .. }) => {
            format!("message from \"{from_name}\"")
        }
        (Role::User, MessageSource::Spawn { from_name, .. }) => {
            format!("task from \"{from_name}\"")
        }
        (Role::User, MessageSource::Reminder) => "reminder".into(),
        (Role::User, MessageSource::Compaction) => "compaction summary".into(),
        (Role::User, MessageSource::Shell) => "user shell".into(),
        (Role::User, MessageSource::Instructions { .. }) => "directory instructions".into(),
    }
}

async fn read_session(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    input: &Value,
) -> Result<ToolOutput, String> {
    let q = str_arg(input, "session")?;
    let page = input
        .get("page")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let size = input
        .get("page_size")
        .and_then(Value::as_u64)
        .unwrap_or(PAGE_SIZE_DEFAULT)
        .clamp(1, PAGE_SIZE_MAX) as usize;
    let live_target = if q.trim() == s.id {
        Some(s.clone())
    } else {
        resolve_live(hub, q, None)?
    };
    if let Some(target) = live_target {
        let (name, window_start, mem_msgs) = {
            let st = target.lock();
            (
                st.info.name.clone(),
                st.window_start_seq,
                st.messages.clone(),
            )
        };
        let all = if window_start > 0 {
            let store = hub.store.clone();
            let tid = target.id.clone();
            let mut prefix = tokio::task::spawn_blocking(move || {
                store.load_messages_range(&tid, 0, window_start)
            })
            .await
            .map_err(|e| format!("reading session failed: {e}"))??;
            prefix.extend(mem_msgs);
            prefix
        } else {
            mem_msgs
        };
        let text = format_session_messages(&name, &all, page, size)?;
        return Ok(ok_with_meta(text, json!({ "session_id": target.id })));
    }
    let store = hub.store.clone();
    let q = q.to_string();
    let (id, persisted) = tokio::task::spawn_blocking(move || {
        let id = resolve_history_id(&store, &q)?;
        store.load(&id).map(|p| (id, p))
    })
    .await
    .map_err(|e| format!("reading session failed: {e}"))??;
    let text = format_session_messages(&persisted.info.name, &persisted.messages, page, size)?;
    Ok(ok_with_meta(text, json!({ "session_id": id })))
}

fn format_session_messages(
    name: &str,
    messages: &[Message],
    page: usize,
    size: usize,
) -> Result<String, String> {
    let n = messages.len();
    let pages = n.div_ceil(size).max(1);
    let cstart = crate::convert::effective_start(messages);
    let compacted = messages
        .get(cstart)
        .is_some_and(|m| m.source == MessageSource::Compaction);
    if n == 0 {
        return Ok(format!("Session \"{name}\" has no messages."));
    }
    if page > pages {
        return Err(format!("Error: page {page} is out of range (1–{pages})."));
    }
    // Newest first: page 1 = last `size` messages.
    let hi = n - (page - 1) * size; // exclusive
    let lo = hi.saturating_sub(size);
    let mut out = format!(
        "Session \"{}\": messages {}–{} of {} (page {}/{}, newest first)\n",
        name,
        lo + 1,
        hi,
        n,
        page,
        pages
    );
    if compacted {
        out.push_str(&format!(
            "Context was compacted at #{}: messages before it are no longer in the model's context.\n",
            cstart + 1
        ));
    }
    for i in (lo..hi).rev() {
        let m = &messages[i];
        let mark = if compacted && i < cstart {
            " (before compaction)"
        } else {
            ""
        };
        out.push_str(&format!(
            "\n#{} [{}] {}{mark}:\n",
            i + 1,
            crate::util::fmt_time(m.time),
            role_label(m)
        ));
        for p in &m.parts {
            match p {
                Part::Text { text, .. } if !text.trim().is_empty() => {
                    out.push_str(&crate::util::truncate_chars(text.trim(), READ_TEXT_CHARS));
                    out.push('\n');
                }
                Part::Image { .. } => out.push_str("[image]\n"),
                Part::Tool {
                    name,
                    purpose,
                    state,
                    output,
                    ..
                } => {
                    out.push_str(&format!(
                        "  → {name}({purpose}) [{}]\n",
                        serde_json::to_string(state)
                            .unwrap_or_default()
                            .trim_matches('"')
                    ));
                    if let Some(o) = output.as_deref().filter(|o| !o.trim().is_empty()) {
                        let t = crate::util::truncate_chars(o.trim(), READ_TOOL_OUTPUT_CHARS);
                        for l in t.lines() {
                            out.push_str(&format!("    {l}\n"));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(e) = &m.error {
            out.push_str(&format!("  (error: {e})\n"));
        }
    }
    Ok(out.trim_end().to_string())
}

async fn create_session(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    input: &Value,
) -> Result<ToolOutput, String> {
    let name = str_arg(input, "name")?;
    let agent = str_arg(input, "agent")?.trim().to_string();
    let prompt = str_arg(input, "prompt")?;
    if prompt.trim().is_empty() {
        return Err("Error: prompt must not be empty.".into());
    }
    let must_report = input
        .get("must_report")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let (cfg, my_agent, my_cwd, my_name, my_model) = {
        let st = s.lock();
        (
            st.cfg.clone(),
            st.info.agent.clone(),
            st.info.cwd.clone(),
            st.info.name.clone(),
            st.info.model.clone(),
        )
    };
    match cfg.agents.get(&agent) {
        Some(a) if a.creatable => {}
        Some(_) => {
            return Err(format!(
                "Error: agent \"{agent}\" cannot be created by other sessions."
            ));
        }
        None => {
            let list: Vec<&str> = cfg
                .agents
                .values()
                .filter(|a| a.creatable && !a.hidden)
                .map(|a| a.name.as_str())
                .collect();
            return Err(format!(
                "Error: unknown agent \"{agent}\". Available: {}",
                list.join(", ")
            ));
        }
    }
    let goal_text = crate::goal::parse_opt_text(input, "goal_text")?;
    let goal_files = crate::goal::parse_opt_files(input, "goal_files")?;
    let files_requested = goal_files.is_some();
    let goal = if goal_text.is_some() || goal_files.is_some() {
        if let Some(ref f) = goal_files {
            crate::goal::check_read_permissions(&cfg, &my_agent, f)?;
            if agent != my_agent {
                crate::goal::check_read_permissions(&cfg, &agent, f)?;
            }
        }
        let raw_goal = ref_proto::SessionGoal {
            text: goal_text.unwrap_or_default(),
            files: goal_files.unwrap_or_default(),
        };
        // Scheme B: relative goal_files resolve against the calling session's cwd.
        let normalized = crate::goal::normalize_goal(
            std::path::Path::new(&my_cwd),
            hub.opts.home.as_deref(),
            raw_goal,
        )?;
        if let Some(ref g) = normalized {
            crate::goal::check_read_permissions(&cfg, &my_agent, &g.files)?;
            if agent != my_agent {
                crate::goal::check_read_permissions(&cfg, &agent, &g.files)?;
            }
        }
        normalized
    } else {
        None
    };
    let cwd = match input
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        Some(c) => {
            let p = crate::util::expand_home(c, hub.opts.home.as_deref());
            let p = std::path::Path::new(&my_cwd).join(p);
            let p = dunce::canonicalize(&p)
                .map_err(|_| format!("Error: directory does not exist: {}", p.display()))?;
            if !p.is_dir() {
                return Err(format!("Error: not a directory: {}", p.display()));
            }
            p.to_string_lossy().to_string()
        }
        None => my_cwd,
    };
    let base = crate::util::normalize_name(name).map_err(|e| format!("Error: {e}"))?;
    // Agent's own model wins; otherwise inherit the creator's model (never a random fallback).
    let has_own_model =
        cfg.agents.get(&agent).is_some_and(|a| a.model.is_some()) || cfg.model.is_some();
    let bound_files =
        files_requested.then(|| goal.as_ref().map_or_else(Vec::new, |g| g.files.clone()));
    let opts = crate::ops::CreateOpts {
        cwd: cwd.clone(),
        agent: Some(agent.clone()),
        model: if has_own_model { None } else { Some(my_model) },
        name: Some(base),
        unique_suffix: true,
        parent: Some(s.id.clone()),
        must_report,
        goal,
    };
    let child = crate::ops::create_session(hub, opts)
        .await
        .map_err(|e| e.message)?;
    let mut text = format!("{}\n{}", spawn_header(&my_name, &s.id), prompt.trim_end());
    if must_report {
        text.push_str(&format!(
            "\n{REPORT_REMINDER_PREFIX}, report the result to \"{my_name}\" with send_message (to: \"{}\").]",
            s.id
        ));
    }
    let msg = user_message(
        MessageSource::Spawn {
            from_id: s.id.clone(),
            from_name: my_name,
        },
        text,
        vec![],
    );
    let msg_id = msg.id.clone();
    let receipt = try_deliver(hub, s, &child, Some(msg), None, false, None)
        .map_err(|_| "Session may have been created; check it before retrying the prompt.")?;
    let cname = &receipt.info.name;
    let mut out = format!(
        "Created session \"{cname}\" (id {}) with agent {agent} in {cwd}. It runs in the background",
        child.id
    );
    if must_report {
        out.push_str("; it will report back via a message.");
    } else {
        out.push('.');
    }
    receipt.warn(&mut out);
    Ok(ok_with_meta(
        out,
        with_bound_goal_files(
            json!({ "session_id": child.id, "message_id": msg_id }),
            bound_files,
        ),
    ))
}

fn plan_resume_goal(
    hub: &Arc<Hub>,
    target: &Arc<Session>,
    caller_cfg: &ref_config::Config,
    caller_agent: &str,
    caller_cwd: &str,
    update: ref_proto::GoalUpdate,
) -> Result<Option<GoalPlan>, String> {
    if update.is_empty() {
        return Ok(None);
    }
    let (target_cfg, target_agent, current) = {
        let st = target.lock();
        (st.cfg.clone(), st.info.agent.clone(), st.info.goal.clone())
    };
    if let Some(ref f) = update.files {
        crate::goal::check_read_permissions(caller_cfg, caller_agent, f)?;
        if target_agent != caller_agent || !std::ptr::eq(target_cfg.as_ref(), caller_cfg) {
            crate::goal::check_read_permissions(&target_cfg, &target_agent, f)?;
        }
    }
    // Scheme B: relative goal_files resolve against the calling session's cwd.
    let next = crate::goal::apply_update(
        std::path::Path::new(caller_cwd),
        hub.opts.home.as_deref(),
        current.as_ref(),
        update,
    )?;
    if let Some(ref g) = next {
        let existing: std::collections::HashSet<&str> = current
            .as_ref()
            .into_iter()
            .flat_map(|c| c.files.iter().map(String::as_str))
            .collect();
        let added: Vec<String> = g
            .files
            .iter()
            .filter(|p| !existing.contains(p.as_str()))
            .cloned()
            .collect();
        crate::goal::check_read_permissions(caller_cfg, caller_agent, &added)?;
        if target_agent != caller_agent || !std::ptr::eq(target_cfg.as_ref(), caller_cfg) {
            crate::goal::check_read_permissions(&target_cfg, &target_agent, &added)?;
        }
    }
    Ok(Some(GoalPlan {
        cfg: target_cfg,
        agent: target_agent,
        before: current,
        next,
    }))
}

async fn resume_session(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    input: &Value,
) -> Result<ToolOutput, String> {
    let (caller_cfg, agent, caller_cwd, can_spawn) = {
        let st = s.lock();
        let a = st.info.agent.clone();
        let ok = st.cfg.agents.get(&a).is_some_and(|ag| ag.can_spawn);
        (st.cfg.clone(), a, st.info.cwd.clone(), ok)
    };
    if !can_spawn {
        return Err(format!(
            "Error: agent \"{agent}\" is not allowed to resume sessions."
        ));
    }
    let q = str_arg(input, "session")?.trim();
    if q.is_empty() {
        return Err("Error: session name or id must not be empty.".into());
    }
    let prompt = match input.get("prompt") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let text = v
                .as_str()
                .ok_or_else(|| "Error: parameter `prompt` must be a string.".to_string())?;
            if text.trim().is_empty() {
                None
            } else {
                if text.len() > MAX_MESSAGE_BYTES {
                    return Err(format!("Error: message exceeds {MAX_MESSAGE_BYTES} bytes."));
                }
                Some(text)
            }
        }
    };
    let goal_update = ref_proto::GoalUpdate {
        text: crate::goal::parse_opt_text(input, "goal_text")?,
        files: crate::goal::parse_opt_files(input, "goal_files")?,
    };
    let files_requested = goal_update.files.is_some();
    let (target, was_live) = if let Some(target) = resolve_live(hub, q, None)? {
        (target, true)
    } else {
        let store = hub.store.clone();
        let q_owned = q.to_string();
        let id = tokio::task::spawn_blocking(move || resolve_history_id(&store, &q_owned))
            .await
            .map_err(|_| "Finding history session failed.")??;
        (crate::ops::get_or_load(hub, &id).await?, false)
    };
    if prompt.is_some() && target.id == s.id {
        return Err("Error: that is your own session; choose another session.".into());
    }
    let goal = plan_resume_goal(hub, &target, &caller_cfg, &agent, &caller_cwd, goal_update)?;
    let changed = goal.is_some();
    let msg = prompt.map(|text| peer_message(s, text));
    let receipt = try_deliver(hub, s, &target, msg, prompt, false, goal)
        .map_err(|_| "Session may have resumed; check it before retrying.")?;
    let info = &receipt.info;
    let mut out = if was_live {
        format!(
            "Session \"{}\" (id {}) is already live (status: {}).",
            info.name,
            target.id,
            status_word(&info.status)
        )
    } else {
        format!(
            "Resumed session \"{}\" (id {}) (agent {}, cwd {}).",
            info.name, target.id, info.agent, info.cwd
        )
    };
    if changed {
        out.push_str(" Updated goal.");
    }
    let bound_files = files_requested.then(|| {
        info.goal
            .as_ref()
            .map_or_else(Vec::new, |g| g.files.clone())
    });
    let meta = if let Some((msg_id, queued)) = &receipt.sent {
        out.push_str(&format!(" Delivered prompt (message id {msg_id})."));
        if *queued {
            out.push_str(" They are busy; it will be read after their current step.");
        }
        json!({ "session_id": target.id, "message_id": msg_id })
    } else {
        json!({ "session_id": target.id })
    };
    receipt.warn(&mut out);
    Ok(ok_with_meta(out, with_bound_goal_files(meta, bound_files)))
}

async fn close_session(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    input: &Value,
    edit: &crate::update::SessionEdit,
) -> Result<ToolOutput, String> {
    let q = str_arg(input, "session")?;
    let target = resolve(hub, q, Some(&s.id))?;
    let name = target.lock().info.name.clone();
    crate::ops::close_peer_in_edit(hub, &target, edit).await?;
    Ok(ok_with_meta(
        format!(
            "Closed session \"{name}\" ({}). It remains in history.",
            target.id
        ),
        json!({ "session_id": target.id }),
    ))
}

// ---------------------------------------------------------------------------
// Slash commands for the user (/peers, /peers-name, /peers-inbox, /peers-outbox).
// They run directly in the backend — no LLM turn, nothing is added to the transcript.
// ---------------------------------------------------------------------------

fn preview(text: &str, max: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::util::truncate_chars(&one, max)
}

fn ago(ms: i64) -> String {
    let secs = (ref_proto::now_ms() - ms).max(0) / 1000;
    if secs < 60 {
        "just now".into()
    } else {
        format!("{} ago", crate::util::fmt_duration(secs))
    }
}

/// Peer message body without the harness header/footer lines.
fn peer_body(m: &Message) -> String {
    let raw = m.raw_text();
    let mut lines: Vec<&str> = raw.lines().collect();
    if lines
        .first()
        .is_some_and(|l| l.starts_with(PEER_HEADER_PREFIX))
    {
        lines.remove(0);
    }
    if lines
        .last()
        .is_some_and(|l| l.starts_with(PEER_FOOTER_PREFIX))
    {
        lines.pop();
    }
    lines.join("\n")
}

/// Alias for `/peers-name` accepted by [`user_command`].
pub(crate) const PEER_COMMAND_NAME_ALIAS: &str = "peername";

pub fn user_command(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    command: &str,
    args: &str,
) -> Result<String, String> {
    match command {
        PEER_COMMAND_PEERS | "list-agents" => Ok(cmd_peers(hub, s)),
        PEER_COMMAND_NAME | PEER_COMMAND_NAME_ALIAS => cmd_name(hub, s, args),
        PEER_COMMAND_INBOX => Ok(cmd_inbox(s)),
        PEER_COMMAND_OUTBOX => Ok(cmd_outbox(hub, s)),
        other => Err(format!("Unknown peer command /{other}")),
    }
}

fn cmd_peers(hub: &Arc<Hub>, s: &Arc<Session>) -> String {
    let infos = hub.infos();
    let me = infos
        .iter()
        .find(|i| i.id == s.id)
        .map(|i| i.name.clone())
        .unwrap_or_default();
    let others: Vec<_> = infos.iter().filter(|i| i.id != s.id).collect();
    let mut out = format!("You are \"{me}\" ({}).\n", s.id);
    if others.is_empty() {
        out.push_str("No other live sessions.");
        return out;
    }
    out.push_str(&format!("Other live sessions ({}):\n", others.len()));
    for i in others {
        let queued = hub
            .session(&i.id)
            .map(|t| t.lock().queue.len())
            .unwrap_or(0);
        out.push_str(&format!(
            "  [{}] {} · \"{}\" · {} · {} · {} · started {}{}\n",
            status_word(&i.status),
            i.name,
            preview(&i.title, LIST_TITLE_CHARS),
            i.agent,
            if i.attached > 0 {
                "foreground"
            } else {
                "background"
            },
            i.cwd,
            ago(i.created_at),
            if queued > 0 {
                format!(" · {queued} queued")
            } else {
                String::new()
            },
        ));
    }
    out.trim_end().to_string()
}

fn cmd_name(hub: &Arc<Hub>, s: &Arc<Session>, args: &str) -> Result<String, String> {
    let args = args.trim();
    if args.is_empty() {
        return Ok(format!("Current name: \"{}\"", s.lock().info.name));
    }
    let name = crate::util::normalize_name(args)?;
    if hub.name_taken(&name, Some(&s.id)) {
        return Err(format!("A live session named \"{name}\" already exists."));
    }
    {
        let mut st = s.lock();
        crate::api::editable(hub, s, &st).map_err(|e| e.message)?;
        st.info.name = name.clone();
        hub.emit_info(&st);
    }
    crate::ops::persist(hub, s);
    Ok(format!("Renamed to \"{name}\"."))
}

fn cmd_inbox(s: &Arc<Session>) -> String {
    let st = s.lock();
    let is_peer = |m: &&Message| {
        matches!(
            m.source,
            MessageSource::Peer { .. } | MessageSource::Spawn { .. }
        )
    };
    let from = |m: &Message| match &m.source {
        MessageSource::Peer { from_name, .. } | MessageSource::Spawn { from_name, .. } => {
            from_name.clone()
        }
        _ => String::new(),
    };
    let queued: Vec<&Message> = st.queue.iter().filter(is_peer).collect();
    let received: Vec<&Message> = st.messages.iter().filter(is_peer).collect();
    if queued.is_empty() && received.is_empty() {
        return "Inbox is empty: no messages from other sessions.".into();
    }
    let mut out = String::new();
    if !queued.is_empty() {
        out.push_str(&format!(
            "{} queued (read after the current step):\n",
            queued.len()
        ));
        for m in &queued {
            out.push_str(&format!(
                "  {} · from \"{}\" · {}\n",
                crate::util::fmt_time(m.time),
                from(m),
                preview(&peer_body(m), PREVIEW_CHARS)
            ));
        }
    }
    if !received.is_empty() {
        let n = received.len();
        out.push_str(&format!(
            "{n} received{}:\n",
            if n > LIST_LAST {
                format!(" (last {LIST_LAST})")
            } else {
                String::new()
            }
        ));
        for m in received.iter().skip(n.saturating_sub(LIST_LAST)) {
            out.push_str(&format!(
                "  {} · from \"{}\" · {}\n",
                crate::util::fmt_time(m.time),
                from(m),
                preview(&peer_body(m), PREVIEW_CHARS)
            ));
        }
    }
    out.trim_end().to_string()
}

fn cmd_outbox(hub: &Arc<Hub>, s: &Arc<Session>) -> String {
    let mut sent: Vec<(String, PeerRecord)> = lock(&hub.peer_msgs)
        .iter()
        .filter(|(_, r)| r.from_id == s.id)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if sent.is_empty() {
        return "Outbox is empty: this session has not sent any messages.".into();
    }
    sent.sort_by_key(|(_, r)| r.time);
    let n = sent.len();
    let mut out = format!(
        "{n} sent message(s){}:\n",
        if n > LIST_LAST {
            format!(" (last {LIST_LAST})")
        } else {
            String::new()
        }
    );
    for (id, r) in sent.iter().skip(n.saturating_sub(LIST_LAST)) {
        let status = delivery_status(hub, r, id);
        out.push_str(&format!(
            "  {} · to \"{}\" · {} · {}\n",
            crate::util::fmt_time(r.time),
            r.to_name,
            status,
            r.preview
        ));
    }
    out.trim_end().to_string()
}
