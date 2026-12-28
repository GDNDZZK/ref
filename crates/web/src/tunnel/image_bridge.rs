//! Per-tunnel RPC correlation. Only a successful get_image on this exact connection can
//! create a lease. Never pass an image reply through, even after cancellation or timeout.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ref_proto::{ERR_READ_ONLY, ImageData};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::value::RawValue;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::{BadFrame, UpMessage};
use crate::image_get::{Generation, ImageStore, Link, Scope};

const MAX_PENDING: usize = 32;
const MAX_CONVERSIONS: usize = 2;
static GLOBAL_CONVERSIONS: Semaphore = Semaphore::const_new(4);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const UNBOUND: &str = "preview_unbound";
const BUSY: &str = "preview_busy";
const TIMEOUT: &str = "preview_timeout";
const INVALID: &str = "preview_invalid_image";
const UNAVAILABLE: &str = "preview_unavailable";
const MISSING: &str = "attachment_missing";
const DAMAGED: &str = "attachment_damaged";

pub(crate) struct PendingImage {
    pub(crate) id: u64,
    pub(crate) scope: Scope,
    pub(crate) generation: Generation,
    pub(crate) markdown: bool,
    pub(crate) retry: bool,
    pub(crate) deadline: Instant,
}

pub(super) enum Direction {
    Upstream(UpMessage),
    Browser(UpMessage),
}

// Use projections instead of materialising prompts, snapshots, tool payloads and deltas.
// Serde still decodes escaped field names and rejects duplicate identifying fields.
#[derive(Deserialize)]
struct Client {
    id: Option<u64>,
    op: Option<String>,
    token: Option<IgnoredAny>,
    session_id: Option<String>,
    message_id: Option<String>,
    image_id: Option<String>,
    web_retry: Option<bool>,
    enabled: Option<bool>,
}

#[derive(Deserialize)]
struct Server<'a> {
    kind: Option<String>,
    id: Option<u64>,
    ok: Option<bool>,
    result: Option<Reply>,
    code: Option<String>,
    session_id: Option<String>,
    #[serde(borrow)]
    event: Option<Event<'a>>,
    sessions: Option<Vec<Info>>,
    change: Option<HistoryChange>,
}

#[derive(Deserialize)]
struct Reply {
    image: Option<IgnoredAny>,
    readonly: Option<bool>,
    removed: Option<bool>,
    session: Option<Info>,
    snapshot: Option<Snapshot>,
    sessions: Option<Vec<Info>>,
}

#[derive(Deserialize)]
struct HistoryChange {
    kind: String,
    session_id: Option<String>,
    session: Option<Info>,
}

#[derive(Deserialize, PartialEq)]
struct Info {
    id: String,
    agent: String,
    cwd: String,
    live: bool,
}

#[derive(Deserialize)]
struct Snapshot {
    info: Info,
    #[serde(default)]
    queued: Vec<MessageId>,
}

#[derive(Deserialize)]
struct MessageId {
    id: String,
}

#[derive(Deserialize)]
struct Event<'a> {
    r#type: String,
    info: Option<Info>,
    message: Option<MessageId>,
    message_id: Option<String>,
    index: Option<usize>,
    #[serde(borrow)]
    messages: Option<&'a RawValue>,
}

#[derive(Default)]
struct Session {
    info: Option<Info>,
    attached: bool,
    queued: Option<Vec<MessageId>>,
}

#[derive(PartialEq)]
enum Rpc {
    Hello,
    Attach(String),
    Undo(String),
    RemoveQueued { sid: String, mid: String },
    Close(String),
    Handled,
    LiveList,
    Other,
}

type Conversion = (PendingImage, Result<Link, &'static str>);

pub(super) struct ImageBridge {
    store: Arc<ImageStore>,
    origin: String,
    readonly: bool,
    scope: Option<Scope>,
    sessions: HashMap<String, Session>,
    watch_all: bool,
    // Reserve *all* in-flight ids, including ordinary RPCs that could otherwise be
    // mistaken for a hello or image response.
    ordinary: HashMap<u64, Rpc>,
    pending: HashMap<u64, PendingImage>,
    discarded: HashMap<u64, Generation>,
    converting: HashMap<u64, Instant>,
    jobs: JoinSet<Conversion>,
}

impl Drop for ImageBridge {
    fn drop(&mut self) {
        if let Some(scope) = &self.scope {
            // A blocking job already running cannot be aborted. Closing the scope also
            // revokes its commit token under the store lock.
            self.store.close(scope);
        }
        self.jobs.abort_all();
    }
}

impl ImageBridge {
    pub(super) fn new(store: Arc<ImageStore>, origin: String, readonly: bool) -> Self {
        Self {
            store,
            origin,
            readonly,
            scope: None,
            sessions: HashMap::new(),
            watch_all: false,
            ordinary: HashMap::new(),
            pending: HashMap::new(),
            discarded: HashMap::new(),
            converting: HashMap::new(),
            jobs: JoinSet::new(),
        }
    }

    // Before hello, readonly is the Web role alone. An observer must not use or
    // see any backend data until that backend has confirmed the same restriction.
    fn awaiting_observer_hello(&self) -> bool {
        self.readonly && self.scope.is_none()
    }

    pub(super) fn request(&mut self, message: UpMessage) -> Result<Direction, BadFrame> {
        if !object(&message) {
            if self.awaiting_observer_hello() {
                return Err(BadFrame);
            }
            return Ok(Direction::Upstream(message));
        }
        // ref-server parses binary messages with from_utf8_lossy too.
        let text = String::from_utf8_lossy(payload(&message));
        let client: Client = serde_json::from_str(&text).map_err(|_| BadFrame)?;
        if let Some(id) = client.id
            && (self.ordinary.contains_key(&id)
                || self.pending.contains_key(&id)
                || self.discarded.contains_key(&id)
                || self.converting.contains_key(&id))
        {
            return Err(BadFrame);
        }
        let sid = client.session_id.as_deref();
        let tracked_id = |id: Option<&str>| {
            id.filter(|s| s.len() <= 1024).map(str::to_owned).ok_or(BadFrame)
        };
        let op = client.op.as_deref().unwrap_or_default();
        if self.awaiting_observer_hello() && op != "hello" {
            return Err(BadFrame);
        }
        let rpc = match op {
            "hello" => {
                if client.id.is_none()
                    || client.token.is_some()
                    || self.scope.is_some()
                    || self.ordinary.values().any(|rpc| *rpc == Rpc::Hello)
                {
                    return Err(BadFrame);
                }
                Rpc::Hello
            }
            "get_image" => return self.image_request(client, message),
            "list_sessions" => Rpc::LiveList,
            "attach" => Rpc::Attach(tracked_id(sid)?),
            "watch_all" => {
                let enabled = client.enabled.ok_or(BadFrame)?;
                if self.watch_all && !enabled {
                    for (sid, session) in &self.sessions {
                        if !session.attached {
                            self.invalidate(Some(sid), None, None);
                        }
                    }
                }
                self.watch_all = enabled;
                Rpc::LiveList
            }
            "undo" => Rpc::Undo(tracked_id(sid)?),
            "close" | "delete" => Rpc::Close(tracked_id(sid)?),
            "remove_queued" => Rpc::RemoveQueued {
                sid: tracked_id(sid)?,
                mid: tracked_id(client.message_id.as_deref())?,
            },
            "detach" => {
                let sid = sid.ok_or(BadFrame)?;
                self.invalidate(Some(sid), None, None);
                if let Some(session) = self.sessions.get_mut(sid) {
                    session.attached = false;
                }
                self.disarm(|rpc| matches!(rpc, Rpc::Attach(id) if id == sid));
                Rpc::Other
            }
            _ => Rpc::Other,
        };
        if let Some(id) = client.id {
            if self.ordinary.len() >= 4096 {
                return Err(BadFrame);
            }
            self.ordinary.insert(id, rpc);
        }
        Ok(Direction::Upstream(message))
    }

    fn image_request(&mut self, client: Client, message: UpMessage) -> Result<Direction, BadFrame> {
        let id = client.id.ok_or(BadFrame)?;
        let reject = |code| Ok(Direction::Browser(error(id, code)));
        let Some(scope) = &self.scope else {
            return reject(UNBOUND);
        };
        let sid = client.session_id.as_deref().ok_or(BadFrame)?;
        let image_id = client.image_id.as_deref().ok_or(BadFrame)?;
        if sid.is_empty() {
            return reject(UNBOUND);
        }
        if sid.len() > 1024 || image_id.len() > 2048 {
            return reject("preview_limit");
        }
        let (mid, part, markdown) = if let Some((mid, i, _)) =
            ref_proto::parse_markdown_image_id(image_id)
        {
            if self.readonly {
                return reject(ERR_READ_ONLY);
            }
            (mid, Some(i), true)
        } else if let Some((mid, i, _)) = ref_proto::parse_image_id(image_id) {
            (mid, Some(i), false)
        } else if let Some((mid, _)) = ref_proto::parse_goal_image_id(image_id) {
            (mid, None, false)
        } else {
            return reject(UNBOUND);
        };
        if mid.is_empty() {
            return reject(UNBOUND);
        }
        // Only live metadata counts for observers, including an upstream-only observer.
        if self.readonly && self.sessions.get(sid).and_then(|s| s.info.as_ref()).is_none() {
            return reject(UNBOUND);
        }
        if self.pending.len() + self.jobs.len() >= MAX_PENDING {
            return reject(BUSY);
        }
        let generation = match self.store.generation(scope, sid, image_id, mid, part) {
            Ok(token) => token,
            Err(e) => return reject(e.code()),
        };
        // An owner can request stored images before seeing a sessions list. Remember
        // the sid so that even a first list omitting it invalidates in-flight work.
        if !self.sessions.contains_key(sid) {
            if self.sessions.len() >= 4096 {
                return reject(BUSY);
            }
            self.sessions.insert(sid.to_owned(), Session::default());
        }
        let request = PendingImage {
            id,
            scope: scope.clone(),
            generation,
            markdown,
            retry: client.web_retry.unwrap_or(false),
            deadline: Instant::now() + REQUEST_TIMEOUT,
        };
        self.pending.insert(id, request);
        // Only forward the actual server RPC. web_retry belongs to this bridge alone.
        let wire = serde_json::json!({
            "id": id, "op": "get_image", "session_id": sid, "image_id": image_id,
        }).to_string();
        Ok(Direction::Upstream(if message.is_binary() {
            UpMessage::binary(wire.into_bytes())
        } else {
            UpMessage::text(wire)
        }))
    }

    pub(super) fn response(&mut self, message: UpMessage) -> Result<Option<UpMessage>, BadFrame> {
        if self.awaiting_observer_hello() {
            self.confirm_observer(&message)?;
            return Ok(Some(message));
        }
        if !object(&message) {
            return Ok(Some(message));
        }
        // For the server's canonical ordering even *scanning* the large string runs off
        // the pump. This hint only selects a worker; it re-parses and checks the whole RPC.
        if let Some(id) = image_hint(payload(&message))
            && let Some(request) = self.pending.remove(&id)
        {
            return Ok(self.convert(request, message));
        }
        let text = match &message {
            UpMessage::Text(text) => text.as_str(),
            _ => std::str::from_utf8(payload(&message)).map_err(|_| BadFrame)?,
        };
        let frame: Server<'_> = serde_json::from_str(text).map_err(|_| BadFrame)?;
        let has_image = frame.result.as_ref().is_some_and(|r| r.image.is_some());
        if frame.kind.as_deref() != Some("response") {
            if has_image {
                return Err(BadFrame);
            }
            self.observe(frame)?;
            return Ok(Some(message));
        }
        let id = frame.id.ok_or(BadFrame)?;
        // Only an explicit upstream denial is a new authorization decision. In
        // particular a timeout (or an unbound result synthesized here) is not.
        let denied = frame.ok == Some(false)
            && matches!(
                frame.code.as_deref(),
                Some("preview_permission" | UNBOUND | ERR_READ_ONLY | MISSING | DAMAGED)
            );
        if let Some(generation) = self.discarded.remove(&id) {
            if denied {
                self.store.deny(&generation);
            }
            return Ok(None);
        }
        if let Some(request) = self.pending.remove(&id) {
            if frame.ok == Some(true) {
                return Ok(self.convert(request, message));
            }
            let code = if frame.ok == Some(false) {
                image_code(frame.code.as_deref())
            } else {
                UNAVAILABLE
            };
            let code = if !denied {
                self.stale(&request).unwrap_or(code)
            } else if self.store.deny(&request.generation) {
                code
            } else {
                UNBOUND
            };
            return Ok(Some(error(id, code)));
        }
        if has_image || self.converting.contains_key(&id) {
            return Err(BadFrame);
        }
        let rpc = self.ordinary.remove(&id);
        if frame.ok == Some(true) {
            self.observe_reply(rpc, frame.result.ok_or(BadFrame)?)?;
        }
        Ok(Some(message))
    }

    fn confirm_observer(&mut self, message: &UpMessage) -> Result<(), BadFrame> {
        #[derive(Deserialize)]
        struct Hello<'a> {
            kind: String,
            id: u64,
            ok: bool,
            #[serde(borrow)]
            result: &'a RawValue,
        }
        // Serde also accepts positional arrays for structs. Require named fields
        // on both objects before relying on a readonly bit from this response.
        if !object(message) {
            return Err(BadFrame);
        }
        let frame: Hello<'_> = serde_json::from_slice(payload(message)).map_err(|_| BadFrame)?;
        if frame.kind != "response"
            || !frame.ok
            || self.ordinary.get(&frame.id) != Some(&Rpc::Hello)
            || !frame.result.get().starts_with('{')
        {
            return Err(BadFrame);
        }
        let reply: Reply = serde_json::from_str(frame.result.get()).map_err(|_| BadFrame)?;
        if reply.image.is_some() {
            return Err(BadFrame);
        }
        let rpc = self.ordinary.remove(&frame.id);
        self.observe_reply(rpc, reply)
    }

    fn stale(&self, request: &PendingImage) -> Option<&'static str> {
        if !self.store.current(&request.generation) {
            Some(UNBOUND)
        } else if Instant::now() >= request.deadline {
            Some(TIMEOUT)
        } else {
            None
        }
    }

    fn convert(&mut self, request: PendingImage, message: UpMessage) -> Option<UpMessage> {
        let id = request.id;
        if let Some(code) = self.stale(&request) {
            return Some(error(id, code));
        }
        // Allow a small envelope in addition to the encoded bytes. Never use this limit
        // for ordinary snapshots. The store checks the exact encoded and decoded lengths.
        let max = if request.markdown {
            (20_usize << 20).div_ceil(3) * 4
        } else {
            64 << 20
        };
        if message.len() > max + 4096 {
            return Some(error(id, "preview_limit"));
        }
        if self.jobs.len() >= MAX_CONVERSIONS {
            return Some(error(id, BUSY));
        }
        let Ok(permit) = GLOBAL_CONVERSIONS.try_acquire() else {
            return Some(error(id, BUSY));
        };
        self.converting.insert(id, request.deadline);
        let store = self.store.clone();
        self.jobs.spawn_blocking(move || {
            let _permit = permit;
            let result = parse_image(id, message).and_then(|image| {
                store.prepare(&request, image).map_err(|e| e.code())
            });
            (request, result)
        });
        None
    }

    // Cancellation-safe in the pump's select!: only remove an id when returning a reply.
    pub(super) async fn completed(&mut self) -> Result<UpMessage, BadFrame> {
        let nearest = self
            .pending
            .values()
            .map(|r| (r.deadline, r.id))
            .chain(self.converting.iter().map(|(&id, &deadline)| (deadline, id)))
            .min();
        let expiry = async {
            let Some((deadline, id)) = nearest else {
                return std::future::pending().await;
            };
            tokio::time::sleep_until(deadline.into()).await;
            id
        };
        tokio::select! {
            id = expiry => {
                // A wedged blocking worker cannot be cancelled safely; close the tunnel
                // and revoke its scope rather than freeing that id for a second request.
                let request = self.pending.remove(&id).ok_or(BadFrame)?;
                if self.discarded.len() >= MAX_PENDING {
                    return Err(BadFrame);
                }
                let code = self.stale(&request).unwrap_or(TIMEOUT);
                self.discarded.insert(id, request.generation);
                Ok(error(id, code))
            }
            done = self.jobs.join_next(), if !self.jobs.is_empty() => {
                let (request, result) = done.ok_or(BadFrame)?.map_err(|_| BadFrame)?;
                let id = request.id;
                self.converting.remove(&id);
                if let Some(code) = self.stale(&request) {
                    return Ok(error(id, code));
                }
                Ok(match result {
                    Ok(link) => UpMessage::text(serde_json::json!({
                        "kind": "response", "id": id, "ok": true, "result": { "image": link },
                    }).to_string()),
                    Err(code) => error(id, code),
                })
            }
        }
    }

    fn invalidate(&self, sid: Option<&str>, mid: Option<&str>, part: Option<usize>) {
        if let Some(scope) = &self.scope {
            self.store.invalidate(scope, sid, mid, part);
        }
    }

    // Keep the RPC id reserved, but don't let a late reply repeat an event's
    // invalidation (or resurrect an attach after detach/close).
    fn disarm(&mut self, matches: impl Fn(&Rpc) -> bool) {
        for rpc in self.ordinary.values_mut() {
            if matches(rpc) {
                *rpc = Rpc::Handled;
            }
        }
    }

    fn observe_reply(&mut self, rpc: Option<Rpc>, reply: Reply) -> Result<(), BadFrame> {
        match rpc {
            Some(Rpc::Hello) => {
                if self.readonly && reply.readonly != Some(true) {
                    return Err(BadFrame);
                }
                self.readonly |= reply.readonly.unwrap_or(false);
                self.scope = Some(self.store.open(self.origin.clone(), self.readonly));
            }
            Some(Rpc::LiveList) => self.live_list(reply.sessions.ok_or(BadFrame)?),
            Some(Rpc::Attach(sid)) => {
                let snapshot = reply.snapshot.ok_or(BadFrame)?;
                if snapshot.info.id != sid {
                    return Err(BadFrame);
                }
                self.info(snapshot.info);
                if let Some(session) = self.sessions.get_mut(&sid) {
                    session.attached = true;
                    session.queued = Some(snapshot.queued);
                }
            }
            Some(Rpc::Handled) => {}
            Some(Rpc::Undo(sid)) => self.invalidate(Some(&sid), None, None),
            Some(Rpc::Close(sid)) => self.closed(&sid),
            Some(Rpc::RemoveQueued { sid, mid }) => {
                if reply.removed == Some(true) {
                    self.invalidate(Some(&sid), Some(&mid), None);
                    if let Some(queue) = self.sessions.get_mut(&sid).and_then(|s| s.queued.as_mut()) {
                        queue.retain(|m| m.id != mid);
                    }
                }
            }
            // set_agent and set_cwd may succeed without changing anything.
            _ => {
                if let Some(info) = reply.session {
                    self.info(info);
                }
            }
        }
        Ok(())
    }

    fn observe(&mut self, frame: Server<'_>) -> Result<(), BadFrame> {
        match frame.kind.as_deref() {
            Some("config_changed") => self.invalidate(None, None, None),
            Some("sessions") => self.live_list(frame.sessions.ok_or(BadFrame)?),
            Some("event") => {
                self.event(
                    frame.session_id.as_deref().ok_or(BadFrame)?,
                    frame.event.ok_or(BadFrame)?,
                )?;
            }
            Some("history_changed") => {
                if let Some(change) = frame.change {
                    if change.kind == "deleted" {
                        self.closed(&change.session_id.ok_or(BadFrame)?);
                    } else if let Some(info) = change.session {
                        self.info(info);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn event(&mut self, sid: &str, event: Event<'_>) -> Result<(), BadFrame> {
        match event.r#type.as_str() {
            "info" => {
                let info = event.info.ok_or(BadFrame)?;
                if info.id != sid {
                    return Err(BadFrame);
                }
                self.info(info);
            }
            "closed" => self.closed(sid),
            "reset" => {
                self.invalidate(Some(sid), None, None);
                self.disarm(|rpc| matches!(rpc, Rpc::Undo(id) if id == sid));
            }
            "removed" => {
                let removed = event.message_id.as_deref().ok_or(BadFrame)?;
                self.invalidate(Some(sid), Some(removed), None);
                self.disarm(|rpc| {
                    matches!(rpc, Rpc::RemoveQueued { sid: id, mid } if id == sid && mid == removed)
                });
            }
            "message" => {
                let message = event.message.ok_or(BadFrame)?;
                self.invalidate(Some(sid), Some(&message.id), None);
            }
            "part" => self.invalidate(Some(sid), event.message_id.as_deref(), event.index),
            "queue" => {
                let messages = event.messages.ok_or(BadFrame)?;
                let queue: Vec<MessageId> =
                    serde_json::from_str(messages.get()).map_err(|_| BadFrame)?;
                let session = self.sessions.entry(sid.to_owned()).or_default();
                // An unrelated queue update can leave the requested item in place.
                // Disarm only when the event actually covers its removal.
                for rpc in self.ordinary.values_mut() {
                    if let Rpc::RemoveQueued { sid: id, mid } = rpc
                        && id.as_str() == sid
                        && session.queued.as_ref().is_none_or(|q| q.iter().any(|m| m.id == *mid))
                        && !queue.iter().any(|m| m.id == *mid)
                    {
                        *rpc = Rpc::Handled;
                    }
                }
                if let Some(old) = session.queued.replace(queue) {
                    for message in old {
                        self.invalidate(Some(sid), Some(&message.id), None);
                    }
                } else {
                    // Watch-all may not have seen the previous queue.
                    self.invalidate(Some(sid), None, None);
                }
            }
            // Streaming deltas cannot replace an image or a completed Markdown part.
            _ => {}
        }
        Ok(())
    }

    fn closed(&mut self, sid: &str) {
        self.invalidate(Some(sid), None, None);
        self.sessions.remove(sid);
        self.disarm(|rpc| matches!(rpc, Rpc::Attach(id) | Rpc::Close(id) if id == sid));
    }

    fn info(&mut self, info: Info) {
        let sid = &info.id;
        if !info.live {
            self.closed(sid);
            return;
        }
        if let Some(session) = self.sessions.get(sid) {
            if session.info.as_ref() == Some(&info) {
                return;
            }
            self.invalidate(Some(sid), None, None);
        }
        let session = self.sessions.entry(sid.clone()).or_default();
        session.info = Some(info);
    }

    fn live_list(&mut self, sessions: Vec<Info>) {
        let mut absent: HashSet<_> = self.sessions.keys().cloned().collect();
        for info in sessions {
            absent.remove(&info.id);
            self.info(info);
        }
        for sid in absent {
            self.closed(&sid);
        }
    }
}

fn payload(message: &UpMessage) -> &[u8] {
    match message {
        UpMessage::Text(text) => text.as_bytes(),
        UpMessage::Binary(bytes) => bytes,
        _ => &[],
    }
}

fn object(message: &UpMessage) -> bool {
    payload(message).iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{')
}

fn image_hint(bytes: &[u8]) -> Option<u64> {
    let prefix = bytes.strip_prefix(br#"{"kind":"response","id":"#)?;
    let end = prefix.iter().take(21).position(|&b| b == b',')?;
    prefix[end..].strip_prefix(br#","ok":true,"result":"#)?;
    std::str::from_utf8(&prefix[..end]).ok()?.parse().ok()
}

fn parse_image(id: u64, message: UpMessage) -> Result<ImageData, &'static str> {
    #[derive(Deserialize)]
    struct Success {
        kind: String,
        id: u64,
        ok: bool,
        result: Image,
    }
    #[derive(Deserialize)]
    struct Image {
        image: ImageData,
    }
    let frame: Success = serde_json::from_slice(payload(&message)).map_err(|_| INVALID)?;
    if frame.kind != "response" || frame.id != id || !frame.ok {
        return Err(INVALID);
    }
    Ok(frame.result.image)
}

fn image_code(code: Option<&str>) -> &'static str {
    [
        ERR_READ_ONLY,
        UNBOUND,
        BUSY,
        TIMEOUT,
        INVALID,
        MISSING,
        DAMAGED,
        "preview_limit",
        "preview_permission",
        "preview_redirect",
    ]
    .into_iter()
    .find(|&known| Some(known) == code)
    .unwrap_or(UNAVAILABLE)
}

fn error(id: u64, code: &'static str) -> UpMessage {
    UpMessage::text(serde_json::json!({
        "kind": "response", "id": id, "ok": false, "result": null,
        "error": "Image unavailable.", "code": code,
    }).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn bridge(web_readonly: bool, backend_readonly: bool) -> ImageBridge {
        let mut bridge = ImageBridge::new(
            Arc::new(ImageStore::new()),
            "http://localhost".into(),
            web_readonly,
        );
        forward(&mut bridge, json!({"id":1, "op":"hello", "token":null}));
        receive(&mut bridge, json!({
            "kind":"response", "ok":true, "id":1, "result":{"readonly":backend_readonly},
        }));
        bridge
    }

    fn request(id: u64, image_id: &str) -> Value {
        json!({"op":"get_image", "id":id, "session_id":"s", "image_id":image_id})
    }

    fn answer(id: u64) -> Value {
        json!({
            "kind":"response", "id":id, "ok":true,
            "result":{"image":{"mime":"image/gif", "data":"R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="}},
        })
    }

    fn denied(id: u64, code: &str) -> Value {
        json!({"kind":"response", "id":id, "ok":false, "code":code, "error":"private"})
    }

    // Prepare synchronously for tests that need a committed lease, not a worker race.
    fn grant(bridge: &mut ImageBridge, image_id: &str) -> Generation {
        forward(bridge, request(100, image_id));
        let pending = bridge.pending.remove(&100).unwrap();
        let image = parse_image(100, UpMessage::text(answer(100).to_string())).unwrap();
        bridge.store.prepare(&pending, image).unwrap();
        pending.generation
    }

    fn read(message: UpMessage) -> Value {
        serde_json::from_slice(payload(&message)).unwrap()
    }

    fn forward(bridge: &mut ImageBridge, request: Value) {
        let msg = UpMessage::text(request.to_string());
        assert!(matches!(bridge.request(msg), Ok(Direction::Upstream(_))));
    }

    fn reject(bridge: &mut ImageBridge, request: Value, code: &str) {
        let msg = UpMessage::text(request.to_string());
        let Direction::Browser(reply) = bridge.request(msg).unwrap() else {
            panic!("unexpected upstream request");
        };
        let reply = read(reply);
        assert_eq!(reply["id"], request["id"]);
        assert_eq!(reply["code"], code);
        assert_eq!(reply["ok"], false);
        assert!(reply["result"].is_null());
    }

    fn receive(bridge: &mut ImageBridge, frame: Value) -> Value {
        let msg = UpMessage::text(frame.to_string());
        read(bridge.response(msg).unwrap().unwrap())
    }

    #[test]
    fn authentication_and_role_are_both_required() {
        let mut fresh = ImageBridge::new(Arc::new(ImageStore::new()), String::new(), false);
        reject(&mut fresh, request(1, "m:0:0"), UNBOUND);
        forward(&mut fresh, json!({"op":"hello", "id":2}));
        receive(&mut fresh, json!({"kind":"response", "id":3, "ok":true, "result":{}}));
        reject(&mut fresh, request(4, "m:0:0"), UNBOUND);
        receive(&mut fresh, json!({"kind":"response", "id":2, "ok":false}));
        reject(&mut fresh, request(5, "m:0:0"), UNBOUND);
        let token = UpMessage::text(r#"{"op":"hello","id":6,"token":"wrong-hop"}"#);
        assert!(fresh.request(token).is_err());

        forward(&mut fresh, json!({"op":"hello", "id":7}));
        receive(&mut fresh, json!({"kind":"response", "id":7, "ok":true, "result":{}}));
        assert!(fresh.scope.is_some() && !fresh.readonly);

        let observer = || ImageBridge::new(Arc::new(ImageStore::new()), String::new(), true);
        let mut waiting = observer();
        for bad in [
            "raw", "[]", r#"{"op":"hello"}"#, r#"{"op":"hello","id":1,"token":"x"}"#,
            r#"{"op":"attach","session_id":"s","id":2}"#,
        ] {
            assert!(waiting.request(UpMessage::binary(bad.as_bytes().to_vec())).is_err());
        }
        forward(&mut waiting, json!({"op":"hello", "id":1}));
        assert!(waiting.request(UpMessage::text(r#"{"op":"hello","id":2}"#)).is_err());
        assert!(waiting.response(UpMessage::binary(vec![1, 2])).is_err());
        for result in [
            json!({}), json!({"readonly":false}), json!({"readonly":"true"}),
            json!([null, true, null, null, null, null]),
        ] {
            let mut waiting = observer();
            forward(&mut waiting, json!({"op":"hello", "id":1}));
            let reply = json!({"kind":"response", "id":1, "ok":true, "result":result});
            assert!(waiting.response(UpMessage::text(reply.to_string())).is_err());
            assert!(waiting.scope.is_none());
        }

        for (web, upstream) in [(true, true), (false, true)] {
            let mut bridge = bridge(web, upstream);
            let markdown = format!("m:m1:{}", "a".repeat(64));
            reject(&mut bridge, request(2, &markdown), ERR_READ_ONLY);
            reject(&mut bridge, request(3, "m:g:0"), UNBOUND);
            receive(&mut bridge, json!({
                "kind":"sessions", "sessions":[{"id":"s", "agent":"a", "cwd":"/", "live":true}],
            }));
            forward(&mut bridge, request(4, "m:g:0"));
            receive(&mut bridge, json!({"kind":"sessions", "sessions":[]}));
            assert_eq!(receive(&mut bridge, answer(4))["code"], UNBOUND);
        }
    }

    #[test]
    fn no_unknown_or_ambiguous_image_frames_pass_through() {
        let mut bridge = bridge(false, false);
        reject(&mut bridge, request(2, "m:unknown:0"), UNBOUND);
        for invalid in [
            r#"{"op":"get_image","image_id":"m:0:0","session_id":"s"}"#,
            r#"{"id":2,"id":3,"op":"get_image","image_id":"m:0:0","session_id":"s"}"#,
            r#"{"id":2,"op":"ping","op":"get_image","image_id":"m:0:0","session_id":"s"}"#,
        ] {
            assert!(bridge.request(UpMessage::text(invalid)).is_err());
        }
        forward(&mut bridge, json!({"id":2,"op":"ping"}));
        assert!(bridge.request(UpMessage::text(request(2, "m:0:0").to_string())).is_err());
        for id in [2, 3] {
            let msg = UpMessage::binary(serde_json::to_vec(&answer(id)).unwrap());
            assert!(bridge.response(msg).is_err());
        }
        forward(&mut bridge, request(4, "m:0:0"));
        let denied = receive(&mut bridge, json!({
            "kind":"response", "id":4, "ok":false, "code":"preview_private_path",
            "error":"/private", "result":answer(4)["result"],
        }));
        assert_eq!(denied["code"], UNAVAILABLE);
        assert!(denied["result"].is_null());
        assert!(!denied.to_string().contains("private"));
    }

    #[tokio::test]
    async fn timeout_tombstones_and_capacity() {
        let mut bridge = bridge(false, false);
        let original = grant(&mut bridge, "m:0:0");
        for id in 2..2 + MAX_PENDING as u64 {
            forward(&mut bridge, request(id, "m:0:0"));
        }
        reject(&mut bridge, request(100, "m:1:0"), BUSY);
        bridge.pending.get_mut(&2).unwrap().deadline = Instant::now();
        let expired = read(bridge.completed().await.unwrap());
        assert_eq!(expired["code"], TIMEOUT);
        assert_eq!(expired["id"], 2);
        let reuse = UpMessage::text(r#"{"id":2,"op":"ping"}"#);
        assert!(bridge.request(reuse).is_err());
        let late = UpMessage::text(answer(2).to_string());
        assert!(bridge.response(late.clone()).unwrap().is_none());
        assert!(bridge.response(late).is_err());
        assert!(bridge.store.current(&original));

        bridge.pending.get_mut(&3).unwrap().deadline = Instant::now();
        assert_eq!(read(bridge.completed().await.unwrap())["code"], TIMEOUT);
        assert!(bridge.store.current(&original));
        let late = UpMessage::text(denied(3, "preview_permission").to_string());
        assert!(bridge.response(late).unwrap().is_none());
        assert!(!bridge.store.current(&original));
        assert!(!bridge.discarded.contains_key(&3));

        bridge.pending.get_mut(&4).unwrap().deadline = Instant::now();
        assert_eq!(read(bridge.completed().await.unwrap())["code"], TIMEOUT);
        let newer = grant(&mut bridge, "m:0:0");
        let late = UpMessage::text(denied(4, ERR_READ_ONLY).to_string());
        assert!(bridge.response(late).unwrap().is_none());
        assert!(bridge.store.current(&newer));

        for id in 200..200 + MAX_PENDING as u64 {
            forward(&mut bridge, request(id, "m:1:0"));
            bridge.pending.get_mut(&id).unwrap().deadline = Instant::now();
            assert_eq!(read(bridge.completed().await.unwrap())["id"], id);
        }
        bridge.pending.get_mut(&5).unwrap().deadline = Instant::now();
        assert!(bridge.completed().await.is_err());
    }

    #[tokio::test]
    async fn binary_retry_out_of_order_and_revocation_during_conversion() {
        let mut bridge = bridge(false, false);
        let wire = br#"{"op":"get_\u0069mage","id":2,"session_id":"s","image_id":"m:0:0","web_retry":true}"#;
        let Direction::Upstream(forwarded) = bridge.request(UpMessage::binary(wire.to_vec())).unwrap() else {
            panic!("expected upstream request");
        };
        assert!(forwarded.is_binary());
        assert_eq!(read(forwarded), request(2, "m:0:0"));
        assert!(bridge.pending[&2].retry);
        forward(&mut bridge, request(3, "m:g:0"));
        forward(&mut bridge, request(4, "n:g:0"));
        for id in [3, 2] {
            let data = serde_json::to_vec(&answer(id)).unwrap();
            assert_eq!(image_hint(&data), Some(id));
            assert!(bridge.response(UpMessage::binary(data)).unwrap().is_none());
        }
        assert_eq!(receive(&mut bridge, answer(4))["code"], BUSY);
        receive(&mut bridge, json!({
            "kind":"event", "session_id":"s",
            "event":{"type":"part", "message_id":"m", "index":0},
        }));
        let mut ids = HashSet::new();
        for _ in 0..2 {
            let frame = read(bridge.completed().await.unwrap());
            let id = frame["id"].as_u64().unwrap();
            assert!(ids.insert(id));
            assert!(!frame.to_string().contains("data"));
            match id {
                2 => assert_eq!(frame["code"], UNBOUND),
                3 => assert_eq!(frame["result"]["image"]["scope"].as_str().unwrap().len(), 64),
                _ => panic!("wrong RPC id"),
            }
        }
        assert!(bridge.response(UpMessage::text(answer(3).to_string())).is_err());

        for ready in [false, true] {
            forward(&mut bridge, request(9, "m:0:0"));
            forward(&mut bridge, request(8, "m:0:0"));
            let data = UpMessage::binary(serde_json::to_vec(&answer(9)).unwrap());
            assert!(bridge.response(data).unwrap().is_none());
            if ready {
                // Force a committed result to be waiting for completed() before denial.
                let done = bridge.jobs.join_next().await.unwrap().unwrap();
                assert!(done.1.is_ok());
                bridge.jobs.spawn(async move { done });
            }
            let rejection = receive(&mut bridge, denied(8, "preview_permission"));
            assert_eq!(rejection["code"], "preview_permission");
            assert!(!rejection.to_string().contains("private"));
            let stale = read(bridge.completed().await.unwrap());
            assert_eq!(stale["id"], 9);
            assert_eq!(stale["code"], UNBOUND);
            assert!(stale["result"].is_null());
            assert!(!stale.to_string().contains("data"));
        }

        forward(&mut bridge, request(7, "m:0:0"));
        let newer = grant(&mut bridge, "m:0:0");
        assert_eq!(receive(&mut bridge, denied(7, ERR_READ_ONLY))["code"], UNBOUND);
        assert!(bridge.store.current(&newer));
    }

    #[test]
    fn mutations_only_revoke_on_change() {
        let info = json!({"id":"s", "agent":"a", "cwd":"/", "live":true});
        let response = |result: Value| json!({"kind":"response", "id":2, "ok":true, "result":result});
        let failure = json!({"kind":"response", "id":2, "ok":false});
        for (op, field) in [("set_cwd", "cwd"), ("set_agent", "agent")] {
            let mut b = bridge(false, false);
            receive(&mut b, json!({"kind":"sessions", "sessions":[info]}));
            let old = grant(&mut b, "m:0:0");
            let command = json!({"id":2, "op":op, "session_id":"s"});
            for reply in [failure.clone(), response(json!({"session":info}))] {
                forward(&mut b, command.clone());
                assert!(b.store.current(&old));
                receive(&mut b, reply);
                assert!(b.store.current(&old));
            }
            let mut changed = info.clone();
            changed[field] = json!("different");
            forward(&mut b, command);
            receive(&mut b, response(json!({"session":changed})));
            assert!(!b.store.current(&old));
        }

        let event = |body: Value| json!({"kind":"event", "session_id":"s", "event":body});
        for (op, change) in [
            ("undo", event(json!({"type":"reset"}))),
            ("remove_queued", event(json!({"type":"queue", "messages":[]}))),
            ("remove_queued", event(json!({"type":"removed", "message_id":"m"}))),
            ("close", event(json!({"type":"closed"}))),
            ("delete", json!({"kind":"history_changed", "change":{"kind":"deleted", "session_id":"s"}})),
        ] {
            let mut b = bridge(false, false);
            receive(&mut b, event(json!({"type":"queue", "messages":[{"id":"m"}]})));
            let old = grant(&mut b, "m:0:0");
            let other = grant(&mut b, "n:0:0");
            let command = json!({"id":2, "op":op, "session_id":"s", "message_id":"m"});
            forward(&mut b, command.clone());
            assert!(b.store.current(&old));
            receive(&mut b, failure.clone());
            assert!(b.store.current(&old));
            let success = if op == "remove_queued" {
                forward(&mut b, command.clone());
                receive(&mut b, response(json!({"removed":false})));
                assert!(b.store.current(&old));
                response(json!({"removed":true}))
            } else {
                response(json!({}))
            };

            // An event is authoritative even before a failure, and its replacement
            // lease must survive the matching success reply.
            forward(&mut b, command.clone());
            receive(&mut b, change.clone());
            assert!(!b.store.current(&old));
            assert_eq!(b.store.current(&other), op == "remove_queued");
            let fresh = grant(&mut b, "m:0:0");
            receive(&mut b, success.clone());
            assert!(b.store.current(&fresh));

            // Without an event the successful reply must do the work itself.
            forward(&mut b, command.clone());
            receive(&mut b, success);
            assert!(!b.store.current(&fresh));
            receive(&mut b, event(json!({"type":"queue", "messages":[{"id":"m"}]})));
            let last = grant(&mut b, "m:0:0");
            forward(&mut b, command);
            receive(&mut b, change);
            receive(&mut b, failure.clone());
            assert!(!b.store.current(&last));
        }
    }

    #[test]
    fn late_attach_does_not_resurrect_a_subscription() {
        for op in ["detach", "close"] {
            let mut b = bridge(false, false);
            let info = json!({"id":"s", "agent":"a", "cwd":"/", "live":true});
            receive(&mut b, json!({"kind":"sessions", "sessions":[info]}));
            forward(&mut b, json!({"id":2, "op":"attach", "session_id":"s"}));
            let old = grant(&mut b, "m:0:0");
            forward(&mut b, json!({"id":3, "op":op, "session_id":"s"}));
            assert_eq!(b.store.current(&old), op == "close");
            receive(&mut b, json!({"kind":"response", "id":3, "ok":true, "result":{}}));
            assert!(!b.store.current(&old));
            receive(&mut b, json!({
                "kind":"response", "id":2, "ok":true, "result":{"snapshot":{"info":info}},
            }));
            assert!(!b.sessions.get("s").is_some_and(|s| s.attached));
        }
    }

    #[test]
    fn invalidate_only_changed_sessions_and_revoke_on_drop() {
        let mut bridge = bridge(false, false);
        let info = json!({"id":"s", "agent":"a", "cwd":"/", "live":true});
        receive(&mut bridge, json!({"kind":"sessions", "sessions":[info]}));
        forward(&mut bridge, json!({"op":"watch_all", "enabled":true}));
        forward(&mut bridge, request(2, "m:0:0"));
        let generation = bridge.pending[&2].generation.clone();
        for event in [
            json!({"type":"info", "info":info}),
            json!({"type":"delta", "message_id":"another", "index":0}),
            json!({"type":"message", "message":{"id":"another"}}),
        ] {
            receive(&mut bridge, json!({"kind":"event", "session_id":"s", "event":event}));
            assert!(bridge.store.current(&generation));
        }
        forward(&mut bridge, json!({"op":"watch_all", "enabled":false}));
        assert!(!bridge.store.current(&generation));
        forward(&mut bridge, request(3, "m:0:0"));
        receive(&mut bridge, json!({
            "kind":"sessions", "sessions":[{"id":"s", "agent":"b", "cwd":"/", "live":true}],
        }));
        assert_eq!(receive(&mut bridge, answer(3))["code"], UNBOUND);
        forward(&mut bridge, request(4, "m:0:0"));
        let generation = bridge.pending[&4].generation.clone();
        let store = bridge.store.clone();
        assert!(store.current(&generation));
        drop(bridge);
        assert!(!store.current(&generation));
    }
}
