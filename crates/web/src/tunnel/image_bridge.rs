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
    discarded: HashSet<u64>,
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
            discarded: HashSet::new(),
            converting: HashMap::new(),
            jobs: JoinSet::new(),
        }
    }

    pub(super) fn request(&mut self, message: UpMessage) -> Result<Direction, BadFrame> {
        if !object(&message) {
            return Ok(Direction::Upstream(message));
        }
        // ref-server parses binary messages with from_utf8_lossy too.
        let text = String::from_utf8_lossy(payload(&message));
        let client: Client = serde_json::from_str(&text).map_err(|_| BadFrame)?;
        if let Some(id) = client.id
            && (self.ordinary.contains_key(&id)
                || self.pending.contains_key(&id)
                || self.discarded.contains(&id)
                || self.converting.contains_key(&id))
        {
            return Err(BadFrame);
        }
        let sid = client.session_id.as_deref();
        let op = client.op.as_deref().unwrap_or_default();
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
            "attach" => Rpc::Attach(sid.filter(|s| s.len() <= 1024).ok_or(BadFrame)?.to_owned()),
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
            "detach" | "close" | "delete" | "undo" | "set_agent" | "set_cwd" => {
                let sid = sid.ok_or(BadFrame)?;
                self.invalidate(Some(sid), None, None);
                if matches!(op, "detach" | "close" | "delete") {
                    if let Some(session) = self.sessions.get_mut(sid) {
                        session.attached = false;
                    }
                    // A pipelined attach may reply after detach. Do not resurrect it.
                    for action in self.ordinary.values_mut() {
                        if matches!(action, Rpc::Attach(id) if id.as_str() == sid) {
                            *action = Rpc::Other;
                        }
                    }
                }
                Rpc::Other
            }
            "remove_queued" => {
                self.invalidate(sid, client.message_id.as_deref(), None);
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
        // A Web observer must not inherit history access even if its upstream is
        // accidentally configured with an owner token. Only live metadata counts.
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
        if self.discarded.remove(&id) {
            return Ok(None);
        }
        if let Some(request) = self.pending.remove(&id) {
            if frame.ok == Some(true) {
                return Ok(self.convert(request, message));
            }
            let code = self.stale(&request).unwrap_or_else(|| image_code(frame.code.as_deref()));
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
                self.discarded.insert(id);
                Ok(error(id, self.stale(&request).unwrap_or(TIMEOUT)))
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

    fn observe_reply(&mut self, rpc: Option<Rpc>, reply: Reply) -> Result<(), BadFrame> {
        match rpc {
            Some(Rpc::Hello) => {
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
            "reset" => self.invalidate(Some(sid), None, None),
            "removed" => self.invalidate(Some(sid), event.message_id.as_deref(), None),
            "message" => {
                let message = event.message.ok_or(BadFrame)?;
                self.invalidate(Some(sid), Some(&message.id), None);
            }
            "part" => self.invalidate(Some(sid), event.message_id.as_deref(), event.index),
            "queue" => {
                let messages = event.messages.ok_or(BadFrame)?;
                let queue = serde_json::from_str(messages.get()).map_err(|_| BadFrame)?;
                let session = self.sessions.entry(sid.to_owned()).or_default();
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
        ERR_READ_ONLY, UNBOUND, BUSY, TIMEOUT, INVALID, "preview_limit", "preview_permission",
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

        for (web, upstream) in [(true, false), (false, true)] {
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
