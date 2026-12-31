//! Per-tunnel RPC correlation. Only a successful get_image on this exact connection can
//! create a lease. Never pass an image reply through, even after cancellation or timeout.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ref_proto::ERR_READ_ONLY;
use serde::de::{Error as _, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::{BadFrame, UpMessage};
use crate::image_get::{Generation, ImageStore, Link, ResourceVariant, Scope};

const MAX_SESSIONS: usize = 4096;
const MAX_QUEUE: usize = 8192;
const TRACKING_BYTES: usize = 8 << 20;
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

pub(super) enum Dispatch {
    Done(Option<UpMessage>),
    Inspect {
        message: UpMessage,
        observer_hello: bool,
    },
}

pub(super) struct Inspected {
    message: UpMessage,
    projection: Option<Projection>,
}

#[derive(Debug)]
pub(super) enum InspectError {
    BadFrame,
    Limit,
}

impl From<BadFrame> for InspectError {
    fn from(_: BadFrame) -> Self {
        Self::BadFrame
    }
}

impl From<serde_json::Error> for InspectError {
    fn from(_: serde_json::Error) -> Self {
        Self::BadFrame
    }
}

// None *inside* the cap represents overflow, never a missing field. Avoid
// allocating from an untrusted size_hint or copying an overlong string.
pub(crate) struct CappedStr<const L: usize>(pub(crate) Option<String>);

impl<const L: usize> CappedStr<L> {
    fn checked(self) -> Result<String, InspectError> {
        self.0.ok_or(InspectError::Limit)
    }
}

impl<'de, const L: usize> Deserialize<'de> for CappedStr<L> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Text<const N: usize>;
        impl<const N: usize> Visitor<'_> for Text<N> {
            type Value = CappedStr<N>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(CappedStr((value.len() <= N).then(|| value.to_owned())))
            }
        }
        d.deserialize_str(Text::<L>)
    }
}

struct CappedVec<T, const L: usize>(Option<Vec<T>>);

impl<'de, T: Deserialize<'de>, const L: usize> Deserialize<'de> for CappedVec<T, L> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct List<T, const N: usize>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for List<T, N> {
            type Value = CappedVec<T, N>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while items.len() < N {
                    let Some(item) = seq.next_element()? else {
                        return Ok(CappedVec(Some(items)));
                    };
                    items.push(item);
                }
                if seq.next_element::<IgnoredAny>()?.is_some() {
                    while seq.next_element::<IgnoredAny>()?.is_some() {}
                    return Ok(CappedVec(None));
                }
                Ok(CappedVec(Some(items)))
            }
        }
        d.deserialize_seq(List::<T, L>(std::marker::PhantomData))
    }
}

impl<T, const L: usize> CappedVec<T, L> {
    fn checked<U>(
        self,
        check: impl Fn(T) -> Result<U, InspectError>,
    ) -> Result<Vec<U>, InspectError> {
        self.0
            .ok_or(InspectError::Limit)?
            .into_iter()
            .map(check)
            .collect()
    }
}

type Sessions = CappedVec<WireInfo, MAX_SESSIONS>;
type Queue = CappedVec<WireId, MAX_QUEUE>;

#[derive(Deserialize)]
struct Server<'a> {
    kind: Option<CappedStr<256>>,
    id: Option<u64>,
    ok: Option<bool>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    code: Option<CappedStr<256>>,
    session_id: Option<CappedStr<1024>>,
    #[serde(borrow)]
    event: Option<Event<'a>>,
    sessions: Option<Sessions>,
    change: Option<HistoryChange>,
}

struct Projection {
    kind: Option<String>,
    id: Option<u64>,
    ok: Option<bool>,
    result: Option<Reply>,
    code: Option<String>,
    session_id: Option<String>,
    event: Option<ProjectedEvent>,
    sessions: Option<Vec<Info>>,
    change: Option<ProjectedChange>,
}

#[derive(Deserialize)]
struct WireReply {
    image: Option<IgnoredAny>,
    readonly: Option<bool>,
    removed: Option<bool>,
    session: Option<WireInfo>,
    snapshot: Option<WireSnapshot>,
    sessions: Option<Sessions>,
}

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
    kind: CappedStr<256>,
    session_id: Option<CappedStr<1024>>,
    session: Option<WireInfo>,
}

struct ProjectedChange {
    kind: String,
    session_id: Option<String>,
    session: Option<Info>,
}

#[derive(Deserialize)]
struct WireInfo {
    id: CappedStr<1024>,
    agent: CappedStr<8192>,
    cwd: CappedStr<8192>,
    live: bool,
}

impl WireInfo {
    fn checked(self) -> Result<Info, InspectError> {
        Ok(Info {
            id: self.id.checked()?,
            agent: self.agent.checked()?,
            cwd: self.cwd.checked()?,
            live: self.live,
        })
    }
}

#[derive(PartialEq)]
struct Info {
    id: String,
    agent: String,
    cwd: String,
    live: bool,
}

#[derive(Deserialize)]
struct WireSnapshot {
    info: WireInfo,
    #[serde(default = "empty_queue")]
    queued: Queue,
}

fn empty_queue() -> Queue {
    CappedVec(Some(Vec::new()))
}

struct Snapshot {
    info: Info,
    queued: Vec<MessageId>,
}

#[derive(Deserialize)]
struct WireId {
    id: CappedStr<1024>,
}

impl WireId {
    fn checked(self) -> Result<MessageId, InspectError> {
        Ok(MessageId {
            id: self.id.checked()?,
        })
    }
}

struct MessageId {
    id: String,
}

fn queue_ids(messages: &[MessageId]) -> HashSet<&str> {
    messages.iter().map(|m| m.id.as_str()).collect()
}

#[derive(Deserialize)]
struct Event<'a> {
    r#type: CappedStr<256>,
    info: Option<WireInfo>,
    message: Option<WireId>,
    message_id: Option<CappedStr<1024>>,
    index: Option<usize>,
    #[serde(borrow)]
    messages: Option<&'a RawValue>,
}

struct ProjectedEvent {
    r#type: String,
    info: Option<Info>,
    message: Option<MessageId>,
    message_id: Option<String>,
    index: Option<usize>,
    queue: Option<Vec<MessageId>>,
}

fn project_event(event: Event<'_>) -> Result<ProjectedEvent, InspectError> {
    let kind = event.r#type.checked()?;
    let queue = if kind == "queue" {
        let items: Queue = serde_json::from_str(event.messages.ok_or(BadFrame)?.get())?;
        Some(items.checked(WireId::checked)?)
    } else {
        None
    };
    Ok(ProjectedEvent {
        r#type: kind,
        info: event.info.map(WireInfo::checked).transpose()?,
        message: event.message.map(WireId::checked).transpose()?,
        message_id: event.message_id.map(CappedStr::checked).transpose()?,
        index: event.index,
        queue,
    })
}

fn project_sessions(list: Sessions) -> Result<Vec<Info>, InspectError> {
    let sessions = list.checked(WireInfo::checked)?;
    let mut seen = HashSet::new();
    if sessions.iter().any(|info| !seen.insert(&info.id)) {
        return Err(InspectError::BadFrame);
    }
    Ok(sessions)
}

fn project_reply(raw: &RawValue) -> Result<Reply, InspectError> {
    // A derived struct would also accept positional arrays.
    if !raw.get().starts_with('{') {
        return Err(InspectError::BadFrame);
    }
    let reply: WireReply = serde_json::from_str(raw.get())?;
    let snapshot = match reply.snapshot {
        Some(snapshot) => Some(Snapshot {
            info: snapshot.info.checked()?,
            queued: snapshot.queued.checked(WireId::checked)?,
        }),
        None => None,
    };
    Ok(Reply {
        image: reply.image,
        readonly: reply.readonly,
        removed: reply.removed,
        session: reply.session.map(WireInfo::checked).transpose()?,
        snapshot,
        sessions: reply.sessions.map(project_sessions).transpose()?,
    })
}

pub(super) fn inspect(message: UpMessage, observer_hello: bool) -> Result<Inspected, InspectError> {
    if !object(&message) {
        // TextDecoder may remove a leading BOM before the page parses the RPC.
        if observer_hello || payload(&message).starts_with(b"\xef\xbb\xbf") {
            return Err(InspectError::BadFrame);
        }
        return Ok(Inspected {
            message,
            projection: None,
        });
    }
    let text = std::str::from_utf8(payload(&message)).map_err(|_| BadFrame)?;
    let frame: Server<'_> = serde_json::from_str(text)?;
    let change = match frame.change {
        Some(change) => Some(ProjectedChange {
            kind: change.kind.checked()?,
            session_id: change.session_id.map(CappedStr::checked).transpose()?,
            session: change.session.map(WireInfo::checked).transpose()?,
        }),
        None => None,
    };
    let projection = Projection {
        kind: frame.kind.map(CappedStr::checked).transpose()?,
        id: frame.id,
        ok: frame.ok,
        result: frame.result.map(project_reply).transpose()?,
        code: frame.code.map(CappedStr::checked).transpose()?,
        session_id: frame.session_id.map(CappedStr::checked).transpose()?,
        event: frame.event.map(project_event).transpose()?,
        sessions: frame.sessions.map(project_sessions).transpose()?,
        change,
    };
    Ok(Inspected {
        message,
        projection: Some(projection),
    })
}

#[derive(Default)]
struct Session {
    info: Option<Info>,
    attached: bool,
    queued: Option<Vec<MessageId>>,
}

#[derive(Default, Clone, Copy)]
struct Tracking {
    bytes: usize,
    ids: usize,
}

impl Tracking {
    fn measure(sid: &str, info: Option<&Info>, queue: Option<&[MessageId]>) -> Self {
        let queue = queue.unwrap_or_default();
        // The key and Info.id are distinct allocations.
        let info_bytes = info.map_or(0, |i| i.id.len() + i.agent.len() + i.cwd.len());
        Self {
            bytes: sid.len() + info_bytes + queue.iter().map(|m| m.id.len()).sum::<usize>(),
            ids: queue.len(),
        }
    }

    fn subtract(&mut self, sid: &str, old: &Session) {
        let old = Self::measure(sid, old.info.as_ref(), old.queued.as_deref());
        self.bytes -= old.bytes;
        self.ids -= old.ids;
    }

    fn forget_queue(&mut self, session: &mut Session) {
        if let Some(queue) = session.queued.take() {
            self.ids -= queue.len();
            self.bytes -= queue.iter().map(|m| m.id.len()).sum::<usize>();
        }
    }

    fn add(&mut self, cost: Self) -> Result<(), InspectError> {
        if self.bytes + cost.bytes > TRACKING_BYTES || self.ids + cost.ids > MAX_QUEUE {
            return Err(InspectError::Limit);
        }
        self.bytes += cost.bytes;
        self.ids += cost.ids;
        Ok(())
    }
}

#[derive(PartialEq)]
enum Rpc {
    Hello,
    WatchOn,
    Attach { sid: String, queue_raced: bool },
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
    tracking: Tracking,
    watch_all: bool,
    watch_confirmed: bool,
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
            tracking: Tracking::default(),
            watch_all: false,
            watch_confirmed: false,
            ordinary: HashMap::new(),
            pending: HashMap::new(),
            discarded: HashMap::new(),
            converting: HashMap::new(),
            jobs: JoinSet::new(),
        }
    }

    // Before hello, readonly is the Web role alone. An observer must not use or
    // see any backend data until that backend has confirmed the same restriction.
    pub(super) fn awaiting_observer_hello(&self) -> bool {
        self.readonly && self.scope.is_none()
    }

    // Only called between pump iterations, i.e. after a successful send.
    // The server awaits ordinary RPCs inline and cannot always answer Ping
    // until the last such request finishes. GetImage has its own deadline.
    pub(super) fn awaiting_rpc(&self) -> bool {
        !self.ordinary.is_empty()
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
            id.filter(|s| s.len() <= 1024)
                .map(str::to_owned)
                .ok_or(BadFrame)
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
            "attach" => Rpc::Attach {
                sid: tracked_id(sid)?,
                queue_raced: false,
            },
            "watch_all" => {
                let enabled = client.enabled.ok_or(BadFrame)?;
                // Only the latest correlated enable can fence old queue events.
                for rpc in self.ordinary.values_mut() {
                    if *rpc == Rpc::WatchOn {
                        *rpc = Rpc::LiveList;
                    }
                }
                if self.watch_all && !enabled {
                    self.watch_confirmed = false;
                    if let Some(scope) = &self.scope {
                        self.store.invalidate_if(scope, |sid, _, _| {
                            self.sessions.get(sid).is_some_and(|s| !s.attached)
                        });
                    }
                    for session in self.sessions.values_mut().filter(|s| !s.attached) {
                        self.tracking.forget_queue(session);
                    }
                }
                self.watch_all = enabled;
                if enabled && !self.watch_confirmed && client.id.is_some() {
                    Rpc::WatchOn
                } else {
                    Rpc::LiveList
                }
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
                    if !self.watch_confirmed {
                        self.tracking.forget_queue(session);
                    }
                }
                self.disarm(|rpc| matches!(rpc, Rpc::Attach { sid: id, .. } if id == sid));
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
        // Numeric fields may have a leading '+' or zeroes. Only the store needs
        // canonical spelling; the RPC below still carries the caller's image_id.
        let (mid, part, markdown, key_id) =
            if let Some((mid, i, _)) = ref_proto::parse_markdown_image_id(image_id) {
                if self.readonly {
                    return reject(ERR_READ_ONLY);
                }
                (mid, Some(i), true, Cow::Borrowed(image_id))
            } else if let Some((mid, i, n)) = ref_proto::parse_image_id(image_id) {
                (
                    mid,
                    Some(i),
                    false,
                    Cow::Owned(ref_proto::image_id(mid, i, n)),
                )
            } else if let Some((mid, n)) = ref_proto::parse_goal_image_id(image_id) {
                (
                    mid,
                    None,
                    false,
                    Cow::Owned(ref_proto::goal_image_id(mid, n)),
                )
            } else {
                return reject(UNBOUND);
            };
        if mid.is_empty() {
            return reject(UNBOUND);
        }
        // Only live metadata counts for observers, including an upstream-only observer.
        if self.readonly
            && self
                .sessions
                .get(sid)
                .and_then(|s| s.info.as_ref())
                .is_none()
        {
            return reject(UNBOUND);
        }
        if self.pending.len() + self.jobs.len() >= MAX_PENDING {
            return reject(BUSY);
        }
        let generation = match self
            .store
            .generation(scope, sid, key_id.as_ref(), mid, part)
        {
            Ok(token) => token,
            Err(e) => return reject(e.code()),
        };
        // An owner can request stored images before seeing a sessions list. Remember
        // the sid so that even a first list omitting it invalidates in-flight work.
        if !self.sessions.contains_key(sid) {
            if self.sessions.len() >= MAX_SESSIONS
                || self
                    .tracking
                    .add(Tracking::measure(sid, None, None))
                    .is_err()
            {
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
        })
        .to_string();
        Ok(Direction::Upstream(if message.is_binary() {
            UpMessage::binary(wire.into_bytes())
        } else {
            UpMessage::text(wire)
        }))
    }

    pub(super) fn begin_response(&mut self, message: UpMessage) -> Result<Dispatch, BadFrame> {
        let observer_hello = self.awaiting_observer_hello();
        // The hint only selects a worker. No unbounded scan before admission.
        if !observer_hello
            && let Some(id) = image_hint(payload(&message))
            && let Some(request) = self.pending.remove(&id)
        {
            return Ok(Dispatch::Done(self.convert(request, message)));
        }
        Ok(Dispatch::Inspect {
            message,
            observer_hello,
        })
    }

    pub(super) fn apply(
        &mut self,
        inspected: Inspected,
    ) -> Result<Option<UpMessage>, InspectError> {
        let Inspected {
            message,
            projection,
        } = inspected;
        let Some(frame) = projection else {
            return Ok(Some(message));
        };
        let has_image = frame.result.as_ref().is_some_and(|r| r.image.is_some());
        if self.awaiting_observer_hello()
            && (frame.kind.as_deref() != Some("response")
                || frame.ok != Some(true)
                || self.ordinary.get(&frame.id.ok_or(BadFrame)?) != Some(&Rpc::Hello)
                || has_image)
        {
            return Err(InspectError::BadFrame);
        }
        if frame.kind.as_deref() != Some("response") {
            if has_image {
                return Err(InspectError::BadFrame);
            }
            self.observe(frame)?;
            return Ok(Some(message));
        }
        let id = frame.id.ok_or(BadFrame)?;
        // Missing attachments can also yield an uncoded upstream failure.
        // Local timeouts and explicit busy/timeout codes never revoke grants.
        let uncoded = frame.ok == Some(false) && frame.code.is_none();
        let denied = frame.ok == Some(false)
            && matches!(
                frame.code.as_deref(),
                Some("preview_permission" | UNBOUND | ERR_READ_ONLY | MISSING | DAMAGED)
            );
        if let Some(generation) = self.discarded.remove(&id) {
            if denied {
                self.store.deny(&generation);
            } else if uncoded {
                self.store.deny_resource(&generation);
            }
            return Ok(None);
        }
        if let Some(request) = self.pending.remove(&id) {
            if frame.ok == Some(true) {
                return Ok(self.convert(request, message));
            }
            if uncoded {
                self.store.deny_resource(&request.generation);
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
            return Err(InspectError::BadFrame);
        }
        let rpc = self.ordinary.remove(&id);
        if frame.ok == Some(true) {
            self.observe_reply(rpc, frame.result.ok_or(BadFrame)?)?;
        }
        Ok(Some(message))
    }

    #[cfg(test)]
    fn response(&mut self, message: UpMessage) -> Result<Option<UpMessage>, BadFrame> {
        match self.begin_response(message)? {
            Dispatch::Done(reply) => Ok(reply),
            Dispatch::Inspect {
                message,
                observer_hello,
            } => {
                let inspected = inspect(message, observer_hello).map_err(|_| BadFrame)?;
                self.apply(inspected).map_err(|_| BadFrame)
            }
        }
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
            let result = parse_image(id, &message).and_then(|image| {
                store
                    .prepare_data(&request, &image.mime, &image.data, image.resource)
                    .map_err(|e| e.code())
            });
            drop(message);
            (request, result)
        });
        None
    }

    pub(super) fn nearest_deadline(&self) -> Option<(Instant, u64)> {
        self.pending
            .values()
            .map(|r| (r.deadline, r.id))
            .chain(
                self.converting
                    .iter()
                    .map(|(&id, &deadline)| (deadline, id)),
            )
            .min()
    }

    // Cancellation-safe in select!: only remove an id when returning a reply.
    pub(super) async fn completed(&mut self) -> Result<UpMessage, BadFrame> {
        let nearest = self.nearest_deadline();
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

    fn observe_reply(&mut self, rpc: Option<Rpc>, reply: Reply) -> Result<(), InspectError> {
        match rpc {
            Some(Rpc::Hello) => {
                if self.readonly && reply.readonly != Some(true) {
                    return Err(InspectError::BadFrame);
                }
                self.readonly |= reply.readonly.unwrap_or(false);
                self.scope = Some(self.store.open(self.origin.clone(), self.readonly));
            }
            Some(Rpc::LiveList) => self.live_list(reply.sessions.ok_or(BadFrame)?)?,
            Some(Rpc::WatchOn) => {
                self.live_list(reply.sessions.ok_or(BadFrame)?)?;
                self.watch_confirmed = true;
            }
            Some(Rpc::Attach { sid, queue_raced }) => {
                let snapshot = reply.snapshot.ok_or(BadFrame)?;
                if snapshot.info.id != sid {
                    return Err(InspectError::BadFrame);
                }
                if queue_raced {
                    // The snapshot may predate an event already applied here.
                    self.project_tracking(&sid, Some(&snapshot.info), Some(&snapshot.queued))?;
                    self.info(snapshot.info, None)?;
                    if let Some(session) = self.sessions.get_mut(&sid) {
                        session.attached = true;
                    }
                } else {
                    self.info(snapshot.info, Some(snapshot.queued))?;
                }
            }
            Some(Rpc::Handled) => {}
            Some(Rpc::Undo(sid)) => self.invalidate(Some(&sid), None, None),
            Some(Rpc::Close(sid)) => self.closed(&sid),
            Some(Rpc::RemoveQueued { sid, mid }) => {
                if reply.removed == Some(true) {
                    self.invalidate(Some(&sid), Some(&mid), None);
                    if let Some(queue) = self.sessions.get_mut(&sid).and_then(|s| s.queued.as_mut())
                    {
                        queue.retain(|m| {
                            if m.id != mid {
                                return true;
                            }
                            self.tracking.ids -= 1;
                            self.tracking.bytes -= m.id.len();
                            false
                        });
                    }
                }
            }
            // set_agent and set_cwd may succeed without changing anything.
            _ => {
                if let Some(info) = reply.session {
                    self.info(info, None)?;
                }
            }
        }
        Ok(())
    }

    fn observe(&mut self, frame: Projection) -> Result<(), InspectError> {
        match frame.kind.as_deref() {
            Some("config_changed") => self.invalidate(None, None, None),
            Some("sessions") => self.live_list(frame.sessions.ok_or(BadFrame)?)?,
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
                        self.info(info, None)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn event(&mut self, sid: &str, event: ProjectedEvent) -> Result<(), InspectError> {
        match event.r#type.as_str() {
            "info" => {
                let info = event.info.ok_or(BadFrame)?;
                if info.id != sid {
                    return Err(InspectError::BadFrame);
                }
                self.info(info, None)?;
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
                let queue = event.queue.ok_or(BadFrame)?;
                let attached = self.sessions.get(sid).is_some_and(|s| s.attached);
                let covered = attached || self.watch_confirmed;
                if covered {
                    self.check_tracking(sid, None, Some(&queue))?;
                } else {
                    self.project_tracking(sid, None, Some(&queue))?;
                }
                for rpc in self.ordinary.values_mut() {
                    if let Rpc::Attach {
                        sid: id,
                        queue_raced,
                    } = rpc
                        && id.as_str() == sid
                    {
                        *queue_raced = true;
                    }
                }
                if !covered {
                    // A trailing event cannot establish a baseline or cover a new removal.
                    self.invalidate(Some(sid), None, None);
                    return Ok(());
                }
                let session = self.sessions.entry(sid.to_owned()).or_default();
                let before = session.queued.as_deref().map(queue_ids);
                let after = queue_ids(&queue);
                // An unrelated queue update can leave the requested item in place.
                // Disarm only when the event actually covers its removal.
                for rpc in self.ordinary.values_mut() {
                    if let Rpc::RemoveQueued { sid: id, mid } = rpc
                        && id.as_str() == sid
                        && before.as_ref().is_none_or(|q| q.contains(mid.as_str()))
                        && !after.contains(mid.as_str())
                    {
                        *rpc = Rpc::Handled;
                    }
                }
                if let Some(scope) = &self.scope {
                    // Watch-all may not have seen the previous queue.
                    self.store.invalidate_if(scope, |s, mid, _| {
                        sid == s && before.as_ref().is_none_or(|q| q.contains(mid))
                    });
                }
                session.queued = Some(queue);
            }
            // Streaming deltas cannot replace an image or a completed Markdown part.
            _ => {}
        }
        Ok(())
    }

    fn closed(&mut self, sid: &str) {
        self.invalidate(Some(sid), None, None);
        if let Some(old) = self.sessions.remove(sid) {
            self.tracking.subtract(sid, &old);
        }
        self.disarm(|rpc| matches!(rpc, Rpc::Attach { sid: id, .. } | Rpc::Close(id) if id == sid));
    }

    // Check at the mutation site, after correlation. Unchanged columns carry
    // over; replacing an attached session's info and queue is a single delta.
    fn check_tracking(
        &mut self,
        sid: &str,
        info: Option<&Info>,
        queue: Option<&[MessageId]>,
    ) -> Result<(), InspectError> {
        self.tracking = self.project_tracking(sid, info, queue)?;
        Ok(())
    }

    fn project_tracking(
        &self,
        sid: &str,
        info: Option<&Info>,
        queue: Option<&[MessageId]>,
    ) -> Result<Tracking, InspectError> {
        let old = self.sessions.get(sid);
        let mut next = self.tracking;
        if let Some(old) = old {
            next.subtract(sid, old);
        } else if self.sessions.len() >= MAX_SESSIONS {
            return Err(InspectError::Limit);
        }
        let info = info.or_else(|| old.and_then(|s| s.info.as_ref()));
        let queue = queue.or_else(|| old.and_then(|s| s.queued.as_deref()));
        next.add(Tracking::measure(sid, info, queue))?;
        Ok(next)
    }

    fn info(&mut self, info: Info, queue: Option<Vec<MessageId>>) -> Result<(), InspectError> {
        let sid = &info.id;
        if !info.live {
            self.closed(sid);
            return Ok(());
        }
        self.check_tracking(sid, Some(&info), queue.as_deref())?;
        if let Some(session) = self.sessions.get(sid)
            && (session.info.as_ref() != Some(&info)
                || (queue.is_some() && session.queued.is_none()))
        {
            self.invalidate(Some(sid), None, None);
        }
        let session = self.sessions.entry(sid.clone()).or_default();
        session.info = Some(info);
        if let Some(queue) = queue {
            session.attached = true;
            session.queued = Some(queue);
        }
        Ok(())
    }

    fn live_list(&mut self, sessions: Vec<Info>) -> Result<(), InspectError> {
        // Duplicates and length were checked by project_sessions. Charge the
        // final set, never the union of two consecutive full lists.
        let mut next = Tracking::default();
        let mut absent: HashSet<_> = self.sessions.keys().cloned().collect();
        let mut changed = HashSet::new();
        for info in &sessions {
            if !info.live {
                absent.insert(info.id.clone());
                continue;
            }
            absent.remove(&info.id);
            let old = self.sessions.get(&info.id);
            if old.is_some_and(|s| s.info.as_ref() != Some(info)) {
                changed.insert(info.id.clone());
            }
            let queue = old.and_then(|s| s.queued.as_deref());
            next.add(Tracking::measure(&info.id, Some(info), queue))?;
        }
        if let Some(scope) = &self.scope {
            self.store.invalidate_if(scope, |sid, _, _| {
                absent.contains(sid) || changed.contains(sid)
            });
        }
        self.disarm(|rpc| {
            matches!(rpc, Rpc::Attach { sid: id, .. } | Rpc::Close(id) if absent.contains(id))
        });
        self.sessions.retain(|id, _| !absent.contains(id));
        for info in sessions.into_iter().filter(|i| i.live) {
            let session = self.sessions.entry(info.id.clone()).or_default();
            session.info = Some(info);
        }
        self.tracking = next;
        Ok(())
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

fn resource_variant<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ResourceVariant>, D::Error> {
    let label = CappedStr::<16>::deserialize(d)?;
    let variants = [ResourceVariant::OriginalV1, ResourceVariant::ObserverV1];
    let variant = variants
        .into_iter()
        .find(|v| Some(v.label()) == label.0.as_deref())
        .ok_or_else(|| D::Error::custom("invalid resource variant"))?;
    Ok(Some(variant))
}

#[derive(Deserialize)]
struct WireImage<'a> {
    #[serde(borrow)]
    mime: Cow<'a, str>,
    #[serde(borrow)]
    data: Cow<'a, str>,
    id: Option<CappedStr<2048>>,
    #[serde(rename = "size")]
    _size: Option<u64>,
    #[serde(skip)]
    resource: Option<ResourceVariant>,
}

fn parse_image(id: u64, message: &UpMessage) -> Result<WireImage<'_>, &'static str> {
    #[derive(Deserialize)]
    struct Success<'a> {
        kind: CappedStr<256>,
        id: u64,
        ok: bool,
        #[serde(borrow)]
        result: &'a RawValue,
    }
    #[derive(Deserialize)]
    struct Image<'a> {
        #[serde(borrow)]
        image: &'a RawValue,
        #[serde(default, deserialize_with = "resource_variant")]
        resource: Option<ResourceVariant>,
    }
    if !object(message) {
        return Err(INVALID);
    }
    let frame: Success<'_> = serde_json::from_slice(payload(message)).map_err(|_| INVALID)?;
    if frame.kind.0.as_deref() != Some("response")
        || frame.id != id
        || !frame.ok
        || !frame.result.get().starts_with('{')
    {
        return Err(INVALID);
    }
    let result: Image<'_> = serde_json::from_str(frame.result.get()).map_err(|_| INVALID)?;
    if !result.image.get().starts_with('{') {
        return Err(INVALID);
    }
    let mut image: WireImage<'_> = serde_json::from_str(result.image.get()).map_err(|_| INVALID)?;
    image.resource = result.resource;
    if image.id.as_ref().is_some_and(|id| id.0.is_none()) {
        return Err("preview_limit");
    }
    if !matches!(
        image.mime.as_ref(),
        "image/gif" | "image/jpeg" | "image/png" | "image/webp"
    ) {
        return Err(INVALID);
    }
    Ok(image)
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
    UpMessage::text(
        serde_json::json!({
            "kind": "response", "id": id, "ok": false, "result": null,
            "error": "Image unavailable.", "code": code,
        })
        .to_string(),
    )
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::sync::mpsc;
    use std::thread;
    use tokio::sync::oneshot;

    fn bridge(web_readonly: bool, backend_readonly: bool) -> ImageBridge {
        let mut bridge = ImageBridge::new(
            Arc::new(ImageStore::new()),
            "http://localhost".into(),
            web_readonly,
        );
        forward(&mut bridge, json!({"id":1, "op":"hello", "token":null}));
        receive(
            &mut bridge,
            json!({
                "kind":"response", "ok":true, "id":1, "result":{"readonly":backend_readonly},
            }),
        );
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
        let message = UpMessage::text(answer(100).to_string());
        let image = parse_image(100, &message).unwrap();
        bridge
            .store
            .prepare_data(&pending, &image.mime, &image.data, image.resource)
            .unwrap();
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
    fn projection_and_borrow_boundaries() {
        let text = answer(2).to_string();
        let plain = UpMessage::text(text.clone());
        let borrowed = parse_image(2, &plain).unwrap();
        assert!(matches!(borrowed.data, Cow::Borrowed(_)));
        assert!(borrowed.resource.is_none());
        let escaped = UpMessage::text(text.replace("R0lG", r"\u00520lG"));
        let owned = parse_image(2, &escaped).unwrap();
        assert!(matches!(owned.data, Cow::Owned(_)));
        assert!(owned.data == borrowed.data);

        let mut nested = answer(2);
        nested["result"]["image"]["resource"] = json!("original-v1");
        let forged = UpMessage::text(nested.to_string());
        assert!(parse_image(2, &forged).unwrap().resource.is_none());
        let marked = |value: &str| {
            let fields = format!(r#""resource":{value},"image":"#);
            UpMessage::text(text.replacen(r#""image":"#, &fields, 1))
        };
        for (value, variant) in [
            (r#""original-v1""#, ResourceVariant::OriginalV1),
            (r#""\u006fbserver-v1""#, ResourceVariant::ObserverV1),
        ] {
            let msg = marked(value);
            let parsed = parse_image(2, &msg).unwrap();
            assert!(parsed.resource == Some(variant));
            assert!(matches!(parsed.data, Cow::Borrowed(_)));
        }
        for bad in [
            "null",
            "true",
            "{}",
            "[]",
            "1",
            r#""""#,
            r#""Original-v1""#,
            r#""original-v1-extra""#,
            r#""original-v1", "\u0072esource":"original-v1""#,
        ] {
            assert!(matches!(parse_image(2, &marked(bad)), Err(INVALID)));
        }

        for bad in [
            format!("\u{feff}{text}"),
            r#"{"kind":"response","id":2,"\u0069d":3}"#.to_owned(),
            r#"{"kind":"response","result":[null,true]}"#.to_owned(),
        ] {
            assert!(matches!(
                inspect(UpMessage::text(bad), false),
                Err(InspectError::BadFrame)
            ));
        }
        let frame = |value: Value| inspect(UpMessage::text(value.to_string()), false);
        let info = json!({"id":"s","agent":"a","cwd":"/","live":true});
        assert!(matches!(
            frame(json!({"kind":"sessions","sessions":[info,info]})),
            Err(InspectError::BadFrame)
        ));
        let items = vec![info; MAX_SESSIONS + 1];
        assert!(matches!(
            frame(json!({"result":{"sessions":items}})),
            Err(InspectError::Limit)
        ));
        let events = |sid: &str, count: usize| {
            let items = vec![json!({"id":"m"}); count];
            frame(json!({
                "kind":"event","session_id":sid,"event":{"type":"queue","messages":items}
            }))
        };
        assert!(matches!(
            events("s", MAX_QUEUE + 1),
            Err(InspectError::Limit)
        ));
        let mut b = bridge(false, false);
        confirm_watch(&mut b);
        b.apply(events("s", MAX_QUEUE).unwrap()).unwrap();
        assert!(matches!(
            b.apply(events("t", 1).unwrap()),
            Err(InspectError::Limit)
        ));
        b.apply(events("s", 0).unwrap()).unwrap();
        assert_eq!(b.tracking.ids, 0);
        let sessions = |prefix: char| {
            (0..MAX_SESSIONS)
                .map(|i| Info {
                    id: format!("{prefix}{i:04}"),
                    agent: String::new(),
                    cwd: "x".repeat(2038),
                    live: true,
                })
                .collect::<Vec<_>>()
        };
        b.live_list(sessions('a')).unwrap();
        b.live_list(sessions('b')).unwrap();
        assert_eq!(b.tracking.bytes, TRACKING_BYTES);
        reject(&mut b, request(2, "m:0:0"), BUSY);
        assert!(matches!(
            b.apply(events("b0000", 1).unwrap()),
            Err(InspectError::Limit)
        ));
        b.closed("b0001");
        b.apply(events("b0000", 1).unwrap()).unwrap();
        assert_eq!(b.tracking.bytes, TRACKING_BYTES - 2048 + 1);
    }

    // Hold a successful conversion between store commit and delivery to the pump.
    fn hold_completion(b: &mut ImageBridge, id: u64) {
        let pending = b.pending.remove(&id).unwrap();
        let msg = UpMessage::text(answer(id).to_string());
        let image = parse_image(id, &msg).unwrap();
        let link = b
            .store
            .prepare_data(&pending, &image.mime, &image.data, image.resource)
            .unwrap();
        b.converting.insert(id, pending.deadline);
        b.jobs.spawn(async move { (pending, Ok(link)) });
    }

    // The worker drops its input after prepare_data, before returning its
    // permit. This gates that tail only, not decoding or the commit itself.
    struct ReturnGate {
        data: Vec<u8>,
        entered: Option<oneshot::Sender<thread::ThreadId>>,
        resume: mpsc::Receiver<()>,
        left: Option<oneshot::Sender<bool>>,
    }

    impl AsRef<[u8]> for ReturnGate {
        fn as_ref(&self) -> &[u8] {
            &self.data
        }
    }

    impl Drop for ReturnGate {
        fn drop(&mut self) {
            if let Some(entered) = self.entered.take() {
                let _ = entered.send(thread::current().id());
            }
            let released = self.resume.recv_timeout(Duration::from_secs(5)).is_ok();
            if let Some(left) = self.left.take() {
                let _ = left.send(released);
            }
        }
    }

    async fn park_conversion(
        b: &mut ImageBridge,
        id: u64,
        key: &str,
    ) -> (Generation, mpsc::Sender<()>, oneshot::Receiver<bool>) {
        forward(b, request(id, key));
        let generation = b.pending[&id].generation.clone();
        assert!(b.store.current(&generation));
        let data = serde_json::to_vec(&answer(id)).unwrap();
        assert_eq!(image_hint(&data), Some(id));
        let (entered, arrival) = oneshot::channel();
        let (release, resume) = mpsc::channel();
        let (left, departed) = oneshot::channel();
        let owner = ReturnGate {
            data,
            entered: Some(entered),
            resume,
            left: Some(left),
        };
        let wire = UpMessage::Binary(axum::body::Bytes::from_owner(owner));
        let caller = thread::current().id();
        assert!(matches!(b.begin_response(wire), Ok(Dispatch::Done(None))));
        assert!(!b.pending.contains_key(&id) && b.converting.contains_key(&id));
        assert!(arrival.await.unwrap() != caller, "conversion ran inline");
        (generation, release, departed)
    }

    // Only the isolated pump child calls this. Its single five-second deadline
    // covers all arrivals, releases, completions and semaphore observations.
    pub(in crate::tunnel) async fn real_conversion_slots() {
        let store = Arc::new(ImageStore::new());
        let open = || {
            let mut b = ImageBridge::new(store.clone(), "http://localhost".into(), false);
            forward(&mut b, json!({"id":1, "op":"hello", "token":null}));
            let hello = success(1, json!({"readonly":false}));
            assert!(receive(&mut b, hello.clone()) == hello);
            assert!(b.scope.is_some());
            b
        };
        let ledger = |b: &ImageBridge, ids: &[u64], free: usize| {
            assert!(b.ordinary.is_empty() && b.pending.is_empty() && b.discarded.is_empty());
            assert_eq!(b.jobs.len(), ids.len());
            assert_eq!(b.converting.len(), ids.len());
            assert!(ids.iter().all(|id| b.converting.contains_key(id)));
            assert_eq!(GLOBAL_CONVERSIONS.available_permits(), free);
        };
        let failed = |frame: Value, id: u64, code: &str| {
            let expected = json!({
                "kind":"response", "id":id, "ok":false, "result":null,
                "error":"Image unavailable.", "code":code,
            });
            assert!(frame == expected, "wrong preview failure for {id}");
        };
        let busy = |b: &mut ImageBridge, id: u64, key: &str| {
            forward(b, request(id, key));
            assert!(store.current(&b.pending[&id].generation));
            // Never park a synchronous rejection on the calling thread.
            failed(receive(b, answer(id)), id, "preview_busy");
        };
        let mut scopes = HashSet::new();
        let mut link = |reply: UpMessage, id: u64| {
            let frame = read(reply);
            let image = &frame["result"]["image"];
            for field in ["scope", "object", "bind"] {
                let hex = image[field].as_str().unwrap();
                assert_eq!(hex.len(), 64);
                assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
            }
            assert!(scopes.insert(image["scope"].as_str().unwrap().to_owned()));
            let expected = json!({"image":{
                "scope":image["scope"], "object":image["object"], "bind":image["bind"],
                "mime":"image/gif", "size":34, "ttl_ms":30_000,
            }});
            assert!(
                frame == success(id, expected),
                "wrong preview link for {id}"
            );
        };
        let release = |send: mpsc::Sender<()>, left: oneshot::Receiver<bool>| async move {
            send.send(()).unwrap();
            assert!(left.await.unwrap(), "worker left without explicit release");
        };
        let one_back = || async {
            let one = GLOBAL_CONVERSIONS.acquire().await.unwrap();
            assert!(GLOBAL_CONVERSIONS.try_acquire().is_err());
            drop(one);
            assert_eq!(GLOBAL_CONVERSIONS.available_permits(), 1);
        };

        // C-local: a third fresh response loses with two global slots idle.
        assert_eq!(MAX_CONVERSIONS, 2);
        assert_eq!(GLOBAL_CONVERSIONS.available_permits(), 4);
        let (mut a, mut b, mut d) = (open(), open(), open());
        let (a1, send_a1, left_a1) = park_conversion(&mut a, 11, "a1:0:0").await;
        ledger(&a, &[11], 3);
        let (a2, send_a2, left_a2) = park_conversion(&mut a, 12, "a2:0:0").await;
        ledger(&a, &[11, 12], 2);
        busy(&mut a, 13, "a3:0:0");
        ledger(&a, &[11, 12], 2);

        // C-global: an idle third bridge cannot convert, but correlation,
        // revocation and the envelope check still precede admission.
        let (b1, send_b1, left_b1) = park_conversion(&mut b, 21, "b1:0:0").await;
        ledger(&b, &[21], 1);
        let (b2, send_b2, left_b2) = park_conversion(&mut b, 22, "b2:0:0").await;
        ledger(&b, &[21, 22], 0);
        ledger(&d, &[], 0);
        busy(&mut d, 31, "d1:0:0");
        ledger(&d, &[], 0);
        forward(&mut d, json!({"id":32, "op":"ping"}));
        assert!(d.ordinary.contains_key(&32));
        let pong = UpMessage::text(success(32, json!({})).to_string());
        assert!(d.response(pong.clone()).unwrap() == Some(pong));
        ledger(&d, &[], 0);
        forward(&mut d, request(33, "stale:0:0"));
        assert!(store.current(&d.pending[&33].generation));
        d.invalidate(Some("s"), Some("stale"), None);
        assert!(!store.current(&d.pending[&33].generation));
        failed(receive(&mut d, answer(33)), 33, "preview_unbound");
        ledger(&d, &[], 0);

        const MD_PLUS_ONE: usize = 27_966_124 + 1;
        forward(&mut d, request(34, &format!("md:m0:{}", "a".repeat(64))));
        assert!(d.pending[&34].markdown && store.current(&d.pending[&34].generation));
        let mut over = Vec::with_capacity(MD_PLUS_ONE);
        serde_json::to_writer(&mut over, &answer(34)).unwrap();
        over.resize(MD_PLUS_ONE, b' ');
        let over = UpMessage::binary(over);
        assert_eq!(over.len(), MD_PLUS_ONE);
        assert_eq!(image_hint(payload(&over)), Some(34));
        let Dispatch::Done(Some(reply)) = d.begin_response(over).unwrap() else {
            panic!("oversized image reached inspection or conversion");
        };
        failed(read(reply), 34, "preview_limit");
        ledger(&d, &[], 0);

        // C-abort: closing A revokes both generations, but the two already
        // running workers keep their permits until individually released.
        assert!(store.current(&a1) && store.current(&a2));
        drop(a);
        assert!(!store.current(&a1) && !store.current(&a2));
        ledger(&d, &[], 0);
        busy(&mut d, 35, "d5:0:0");
        ledger(&d, &[], 0);
        release(send_a1, left_a1).await;
        one_back().await;
        let (d6, send_d6, left_d6) = park_conversion(&mut d, 36, "d6:0:0").await;
        ledger(&d, &[36], 0);
        busy(&mut d, 37, "d7:0:0");
        ledger(&d, &[36], 0);

        // C-unclaimed: one global slot is free while both local jobs are
        // still registered. Only B1 can be ready at the first completed().
        assert!(store.current(&b1) && store.current(&b2));
        forward(&mut b, request(23, "b1:0:0"));
        let refusal = receive(&mut b, denied(23, "preview_permission"));
        failed(refusal, 23, "preview_permission");
        assert!(!store.current(&b1) && store.current(&b2));
        ledger(&b, &[21, 22], 0);
        release(send_b1, left_b1).await;
        one_back().await;
        ledger(&b, &[21, 22], 1);
        busy(&mut b, 24, "b4:0:0");
        ledger(&b, &[21, 22], 1);
        failed(read(b.completed().await.unwrap()), 21, "preview_unbound");
        ledger(&b, &[22], 1);
        release(send_b2, left_b2).await;
        link(b.completed().await.unwrap(), 22);
        ledger(&b, &[], 2);
        release(send_d6, left_d6).await;
        link(d.completed().await.unwrap(), 36);
        ledger(&d, &[], 3);
        release(send_a2, left_a2).await;
        let all = GLOBAL_CONVERSIONS.acquire_many(4).await.unwrap();
        assert!(GLOBAL_CONVERSIONS.try_acquire().is_err());
        drop(all);
        assert!(store.current(&b2) && store.current(&d6));
        drop((b, d));
        assert!(!store.current(&b2) && !store.current(&d6));

        let mut fresh = open();
        ledger(&fresh, &[], 4);
        forward(&mut fresh, request(41, "fresh:0:0"));
        let reply = UpMessage::binary(serde_json::to_vec(&answer(41)).unwrap());
        assert!(matches!(
            fresh.begin_response(reply),
            Ok(Dispatch::Done(None))
        ));
        link(fresh.completed().await.unwrap(), 41);
        ledger(&fresh, &[], 4);
    }

    #[tokio::test]
    async fn equivalent_image_ids_share_decisions() {
        const KEYS_PER_SCOPE: usize = 512;
        let mut b = bridge(false, false);
        let scope = b.scope.as_ref().unwrap();
        let reserved: Vec<_> = (1..KEYS_PER_SCOPE)
            .map(|n| {
                let id = ref_proto::image_id("m", 0, n);
                b.store.generation(scope, "s", &id, "m", Some(0)).unwrap()
            })
            .collect();
        let original = grant(&mut b, "m:0:0");
        reject(&mut b, request(2, "m:1:0"), BUSY);
        let alias = request(9, "m:+00:00");
        let mut wire = alias.clone();
        wire["web_retry"] = true.into();
        let msg = UpMessage::binary(serde_json::to_vec(&wire).unwrap());
        let Direction::Upstream(sent) = b.request(msg).unwrap() else {
            panic!("alias consumed another key");
        };
        assert!(sent.is_binary());
        assert_eq!(read(sent), alias);
        assert!(b.pending[&9].retry);
        forward(&mut b, request(8, "m:00:+0"));
        let converting = b.pending.remove(&9).unwrap();
        assert_eq!(receive(&mut b, denied(8, MISSING))["code"], MISSING);
        assert!(!b.store.current(&original));
        assert!(!b.store.current(&converting.generation));
        drop(reserved);

        // Even a fresh entry with the same fields must reject the old worker.
        b.invalidate(Some("s"), Some("m"), Some(0));
        forward(&mut b, request(7, "m:0:0"));
        let msg = UpMessage::text(answer(9).to_string());
        let image = parse_image(9, &msg).unwrap();
        let result = b
            .store
            .prepare_data(&converting, &image.mime, &image.data, image.resource);
        assert_eq!(result.err().unwrap().code(), UNBOUND);
        assert!(!b.store.deny(&converting.generation));
        assert!(b.store.current(&b.pending[&7].generation));
        reject(
            &mut b,
            request(6, &format!("m:0:{}", "0".repeat(2045))),
            "preview_limit",
        );

        for (canonical, alias) in [("a:01:2:3", "a:01:+02:003"), ("m:g:0", "m:g:+00")] {
            forward(&mut b, request(5, canonical));
            forward(&mut b, request(4, alias));
            b.pending.get_mut(&4).unwrap().deadline = Instant::now();
            assert_eq!(read(b.completed().await.unwrap())["code"], TIMEOUT);
            hold_completion(&mut b, 5);
            let late = UpMessage::text(denied(4, DAMAGED).to_string());
            assert!(b.response(late).unwrap().is_none());
            assert_eq!(read(b.completed().await.unwrap())["code"], UNBOUND);
            assert!(b.discarded.is_empty());
        }
    }

    fn live_info(id: &str) -> Value {
        json!({"id":id, "agent":"a", "cwd":"/", "live":true})
    }

    fn success(id: u64, result: Value) -> Value {
        json!({"kind":"response", "id":id, "ok":true, "result":result})
    }

    fn watch_ack(id: u64) -> Value {
        success(id, json!({"sessions":[live_info("s"), live_info("t")]}))
    }

    fn confirm_watch(b: &mut ImageBridge) {
        forward(b, json!({"op":"watch_all", "enabled":true, "id":20}));
        receive(b, watch_ack(20));
    }

    fn queue_event(sid: &str, messages: Value) -> Value {
        json!({"kind":"event", "session_id":sid, "event":{"type":"queue", "messages":messages}})
    }

    fn check_cost(b: &ImageBridge) {
        let mut total = Tracking::default();
        for (sid, s) in &b.sessions {
            let cost = Tracking::measure(sid, s.info.as_ref(), s.queued.as_deref());
            total.add(cost).unwrap();
        }
        assert_eq!(b.tracking.bytes, total.bytes);
        assert_eq!(b.tracking.ids, total.ids);
    }

    fn apply_metadata(b: &mut ImageBridge, frame: Value) -> Result<(), InspectError> {
        let wire = UpMessage::text(frame.to_string());
        let result = inspect(wire.clone(), false).and_then(|frame| b.apply(frame));
        check_cost(b);
        let forwarded = result?.unwrap();
        assert!(payload(&forwarded) == payload(&wire));
        Ok(())
    }

    fn metadata_limit(b: &mut ImageBridge, frame: Value) {
        let before = (b.sessions.len(), b.tracking.ids, b.tracking.bytes);
        assert!(matches!(apply_metadata(b, frame), Err(InspectError::Limit)));
        assert_eq!((b.sessions.len(), b.tracking.ids, b.tracking.bytes), before);
    }

    fn projection_fields() {
        // UTF-8 and a JSON escape: neither character count nor wire length is the cap.
        let field = |bytes: usize| format!("x\n{}", "é".repeat(bytes / 2 - 1));
        let short = field(256);
        let id = field(1024);
        let path = field(8192);
        let info = json!({"id":id, "agent":path, "cwd":path, "live":true});
        let frame = json!({
            "kind":short, "code":short, "session_id":id, "sessions":[info],
            "change":{"kind":short, "session_id":id, "session":info},
            "event":{"type":short, "info":info, "message":{"id":id}, "message_id":id},
            "result":{"session":info, "sessions":[info],
                      "snapshot":{"info":info, "queued":[{"id":id}]}}
        });
        let project = |v: &Value| inspect(UpMessage::text(v.to_string()), false);
        project(&frame).unwrap();
        let overflow = |pointer: &str| {
            let mut next = frame.clone();
            let value = next.pointer_mut(pointer).unwrap();
            *value = format!("{}x", value.as_str().unwrap()).into();
            assert!(
                matches!(project(&next), Err(InspectError::Limit)),
                "{pointer}"
            );
        };
        for pointer in [
            "/kind",
            "/code",
            "/session_id",
            "/change/kind",
            "/change/session_id",
            "/event/type",
            "/event/message/id",
            "/event/message_id",
            "/result/snapshot/queued/0/id",
        ] {
            overflow(pointer);
        }
        for info in [
            "/sessions/0",
            "/change/session",
            "/event/info",
            "/result/session",
            "/result/sessions/0",
            "/result/snapshot/info",
        ] {
            for name in ["id", "agent", "cwd"] {
                overflow(&format!("{info}/{name}"));
            }
        }

        let mut b = bridge(false, false);
        confirm_watch(&mut b);
        apply_metadata(&mut b, queue_event("s", json!([{"id":id}]))).unwrap();
        metadata_limit(&mut b, queue_event("s", json!([{"id":format!("{id}x")}])));
        assert!(b.sessions["s"].queued.as_ref().unwrap()[0].id == id);
        let remove = |sid: &str, mid: &str| json!({"op":"remove_queued", "id":2, "session_id":sid, "message_id":mid});
        let extra = format!("{id}x");
        for invalid in [remove(&extra, &id), remove(&id, &extra)] {
            assert!(b.request(UpMessage::text(invalid.to_string())).is_err());
        }
        forward(&mut b, remove(&id, &id));
        let image = |sid: &str, mid: &str, digits: usize| {
            let mut image = request(3, &format!("{mid}:0:{}", "0".repeat(digits)));
            image["session_id"] = sid.into();
            image
        };
        let digits = 2048 - id.len() - ":0:".len();
        for invalid in [
            image(&extra, &id, 1),
            image(&id, &extra, 1),
            image(&id, &id, digits + 1),
        ] {
            reject(&mut b, invalid, "preview_limit");
        }
        forward(&mut b, image(&id, &id, digits));
        assert!(b.sessions.contains_key(&id));
        check_cost(&b);
    }

    fn session_capacity() {
        let mut b = bridge(false, false);
        let list = |prefix: char, count: usize| {
            (0..count)
                .map(|i| live_info(&format!("{prefix}{i}")))
                .collect::<Vec<_>>()
        };
        let top = |items: Vec<Value>| json!({"kind":"sessions", "sessions":items});
        let result = |items: Vec<Value>| success(2, json!({"sessions":items}));
        apply_metadata(&mut b, top(list('a', MAX_SESSIONS))).unwrap();
        metadata_limit(&mut b, top(list('a', MAX_SESSIONS + 1)));
        forward(&mut b, json!({"op":"list_sessions", "id":2}));
        metadata_limit(&mut b, result(list('b', MAX_SESSIONS + 1)));
        let duplicates = result(vec![live_info("s"), live_info("s")]);
        assert!(matches!(
            apply_metadata(&mut b, duplicates),
            Err(InspectError::BadFrame)
        ));
        assert!(b.sessions.contains_key("a0"));
        apply_metadata(&mut b, result(list('b', MAX_SESSIONS))).unwrap();
        assert!(!b.sessions.contains_key("a0"));
        assert_eq!(b.sessions.len(), MAX_SESSIONS);

        let add = json!({
            "kind":"history_changed", "change":{"kind":"updated", "session":live_info("t")}
        });
        metadata_limit(&mut b, add.clone());
        reject(&mut b, request(3, "m:0:0"), BUSY);
        apply_metadata(
            &mut b,
            json!({
                "kind":"history_changed", "change":{"kind":"deleted", "session_id":"b0"}
            }),
        )
        .unwrap();
        forward(&mut b, request(3, "m:0:0"));
        assert_eq!(b.sessions.len(), MAX_SESSIONS);
        check_cost(&b);
        for op in ["close", "delete"] {
            forward(&mut b, json!({"id":4, "op":op, "session_id":"s"}));
            apply_metadata(&mut b, success(4, json!({}))).unwrap();
            assert!(!b.sessions.contains_key("s"));
            if op == "close" {
                apply_metadata(&mut b, success(5, json!({"session":live_info("s")}))).unwrap();
            }
        }
        assert!(!b.store.current(&b.pending[&3].generation));
        apply_metadata(&mut b, add).unwrap();
        assert_eq!(b.sessions.len(), MAX_SESSIONS);
    }

    fn queue_and_byte_capacity() {
        let mut b = bridge(false, false);
        confirm_watch(&mut b);
        let attach = |b: &mut ImageBridge, sid: &str| {
            forward(b, json!({"op":"attach", "session_id":sid, "id":2}));
        };
        let snapshot = |info: Value, queued: Vec<Value>| {
            success(2, json!({"snapshot":{"info":info, "queued":queued}}))
        };
        let messages = |count| vec![json!({"id":"m"}); count];
        attach(&mut b, "s");
        metadata_limit(&mut b, snapshot(live_info("s"), messages(MAX_QUEUE + 1)));
        apply_metadata(&mut b, snapshot(live_info("s"), messages(MAX_QUEUE))).unwrap();
        assert_eq!(b.tracking.ids, MAX_QUEUE);
        let event = |n| queue_event("s", Value::Array(messages(n)));
        apply_metadata(&mut b, event(MAX_QUEUE)).unwrap();
        metadata_limit(&mut b, event(MAX_QUEUE + 1));
        metadata_limit(&mut b, queue_event("t", json!([{"id":"n"}])));
        attach(&mut b, "t");
        metadata_limit(&mut b, snapshot(live_info("t"), messages(1)));
        assert!(!b.sessions["t"].attached);
        forward(
            &mut b,
            json!({
                "op":"remove_queued", "id":3, "session_id":"s", "message_id":"m"
            }),
        );
        apply_metadata(&mut b, success(3, json!({"removed":true}))).unwrap();
        assert_eq!((b.tracking.ids, b.tracking.bytes), (0, 8));

        // Leave one id and 1024 bytes minus both sid keys and their info records.
        let full = vec![json!({"id":"x".repeat(1024)}); MAX_QUEUE - 1];
        apply_metadata(&mut b, queue_event("s", Value::Array(full))).unwrap();
        let last = |size| json!({"id":"y".repeat(size)});
        let left = 1024 - 8;
        metadata_limit(&mut b, queue_event("t", json!([last(left + 1)])));
        apply_metadata(&mut b, queue_event("t", json!([last(left)]))).unwrap();
        assert_eq!(
            (b.tracking.ids, b.tracking.bytes),
            (MAX_QUEUE, TRACKING_BYTES)
        );
        let mut unknown = request(4, "m:0:0");
        unknown["session_id"] = "u".into();
        reject(&mut b, unknown.clone(), BUSY);
        assert!(!b.sessions.contains_key("u"));
        let mut existing = request(7, "m:0:0");
        existing["session_id"] = "t".into();
        forward(&mut b, existing);
        let unchanged = live_info("t");
        apply_metadata(
            &mut b,
            json!({
                "kind":"event", "session_id":"t", "event":{"type":"info", "info":unchanged}
            }),
        )
        .unwrap();
        apply_metadata(
            &mut b,
            json!({
                "kind":"history_changed", "change":{"kind":"updated", "session":unchanged}
            }),
        )
        .unwrap();
        apply_metadata(&mut b, success(5, json!({"session":unchanged}))).unwrap();
        let mut info = live_info("t");
        info["cwd"] = "//".into();
        metadata_limit(
            &mut b,
            json!({
                "kind":"event", "session_id":"t", "event":{"type":"info", "info":info}
            }),
        );
        metadata_limit(
            &mut b,
            json!({
                "kind":"history_changed", "change":{"kind":"updated", "session":info}
            }),
        );
        metadata_limit(&mut b, success(5, json!({"session":info})));
        metadata_limit(
            &mut b,
            json!({"kind":"sessions", "sessions":[info, live_info("s")]}),
        );
        forward(&mut b, json!({"op":"list_sessions", "id":6}));
        metadata_limit(
            &mut b,
            success(6, json!({"sessions":[info, live_info("s")]})),
        );
        assert_eq!(b.sessions["t"].info.as_ref().unwrap().cwd, "/");
        attach(&mut b, "t");
        metadata_limit(&mut b, snapshot(info.clone(), vec![last(left)]));
        assert!(b.store.current(&b.pending[&7].generation));
        attach(&mut b, "t");
        apply_metadata(&mut b, snapshot(info, vec![last(left - 1)])).unwrap();
        assert!(b.sessions["t"].attached);
        assert!(!b.store.current(&b.pending[&7].generation));
        assert_eq!(
            (b.tracking.ids, b.tracking.bytes),
            (MAX_QUEUE, TRACKING_BYTES)
        );
        apply_metadata(
            &mut b,
            json!({
                "kind":"event", "session_id":"s", "event":{"type":"closed"}
            }),
        )
        .unwrap();
        assert_eq!((b.tracking.ids, b.tracking.bytes), (1, 1024 - 4));
        forward(&mut b, unknown);
        check_cost(&b);
        assert_eq!(b.tracking.bytes, 1024 - 3);
    }

    #[tokio::test]
    async fn tracking_and_projection_at_real_caps() {
        assert_eq!(
            (MAX_SESSIONS, MAX_QUEUE, TRACKING_BYTES),
            (4096, 8192, 8 << 20)
        );
        assert_eq!(MAX_PENDING, 32);
        projection_fields();
        session_capacity();
        queue_and_byte_capacity();

        let mut b = bridge(false, false);
        let ordinary = |id: u64| json!({"op":"get_config", "id":id});
        for id in 1..=4096 {
            forward(&mut b, ordinary(id));
        }
        assert!(
            b.request(UpMessage::text(ordinary(4097).to_string()))
                .is_err()
        );
        assert_eq!(b.ordinary.len(), 4096);
        receive(&mut b, denied(1, BUSY));
        forward(&mut b, ordinary(4097));

        // Hold one committed job without touching the process-wide conversion pool.
        let first = 4098;
        for id in first..first + 32 {
            forward(&mut b, request(id, "m:0:0"));
        }
        hold_completion(&mut b, first);
        assert_eq!((b.pending.len(), b.jobs.len()), (31, 1));
        let next = first + 32;
        reject(&mut b, request(next, "m:0:0"), BUSY);
        assert_eq!(read(b.completed().await.unwrap())["ok"], true);
        forward(&mut b, request(next, "m:0:0"));
        for id in first + 1..=next {
            b.pending.get_mut(&id).unwrap().deadline = Instant::now();
            let timeout = read(b.completed().await.unwrap());
            assert_eq!(timeout["id"], id);
            assert_eq!(timeout["code"], TIMEOUT);
        }
        assert_eq!((b.ordinary.len(), b.discarded.len()), (4096, 32));
        forward(&mut b, request(next + 1, "m:0:0"));
        b.pending.get_mut(&(next + 1)).unwrap().deadline = Instant::now();
        assert!(b.completed().await.is_err());
        assert_eq!(b.discarded.len(), 32);
    }

    #[tokio::test]
    async fn queue_baseline_requires_continuous_coverage() {
        let on = |id: u64| json!({"op":"watch_all", "enabled":true, "id":id});
        let off = json!({"op":"watch_all", "enabled":false});
        let detach = json!({"op":"detach", "session_id":"s"});
        let attach = json!({"id":2, "op":"attach", "session_id":"s"});
        let snapshot = success(2, json!({"snapshot":{"info":live_info("s"), "queued":[]}}));
        let empty = queue_event("s", json!([]));
        let next = queue_event("s", json!([{"id":"m"}, {"id":"m"}]));
        let mut b = bridge(false, false);
        forward(&mut b, attach.clone());
        receive(&mut b, snapshot.clone());
        receive(&mut b, next.clone());
        check_cost(&b);
        assert_eq!(b.tracking.ids, 2);
        forward(&mut b, on(3));
        for _ in 0..2 {
            forward(&mut b, detach.clone());
            assert!(b.sessions["s"].queued.is_none());
            check_cost(&b);
        }
        forward(&mut b, off.clone());
        receive(&mut b, watch_ack(3));
        assert!(!b.watch_confirmed);
        assert_eq!(receive(&mut b, next.clone()), next);
        assert!(b.sessions["s"].queued.is_none());
        check_cost(&b);

        forward(&mut b, on(4));
        forward(&mut b, on(5));
        receive(&mut b, watch_ack(4));
        receive(&mut b, watch_ack(6)); // wrong id
        forward(&mut b, json!({"op":"list_sessions", "id":7}));
        receive(&mut b, watch_ack(7));
        assert!(!b.watch_confirmed && b.awaiting_rpc());
        receive(&mut b, denied(5, BUSY));
        forward(&mut b, json!({"op":"watch_all", "enabled":true}));
        assert!(!b.watch_confirmed && !b.awaiting_rpc());
        forward(&mut b, on(8));
        forward(
            &mut b,
            json!({
                "op":"remove_queued", "id":9, "session_id":"s", "message_id":"m"
            }),
        );
        let old = grant(&mut b, "m:0:0");
        receive(&mut b, empty.clone());
        assert!(!b.store.current(&old));
        assert!(b.sessions["s"].queued.is_none());
        receive(&mut b, watch_ack(8));
        assert!(b.watch_confirmed && b.sessions["s"].queued.is_none());
        let removed = grant(&mut b, "m:0:0");
        receive(&mut b, success(9, json!({"removed":true})));
        assert!(!b.store.current(&removed)); // trailing queue did not disarm remove
        check_cost(&b);

        forward(&mut b, request(10, "m:0:0"));
        hold_completion(&mut b, 10);
        forward(&mut b, request(11, "m:0:0"));
        receive(&mut b, empty.clone());
        assert_eq!(read(b.completed().await.unwrap())["code"], UNBOUND);
        let fresh = grant(&mut b, "m:0:0");
        assert_eq!(receive(&mut b, answer(11))["code"], UNBOUND);
        receive(&mut b, empty.clone());
        assert!(b.store.current(&fresh));

        // Watch remains continuous across another enable and a racing attach.
        forward(&mut b, on(12));
        forward(&mut b, attach.clone());
        receive(&mut b, next.clone());
        receive(&mut b, watch_ack(12));
        receive(&mut b, snapshot.clone());
        assert!(b.sessions["s"].attached && b.store.current(&fresh));
        assert_eq!(b.tracking.ids, 2);
        forward(&mut b, off.clone());
        check_cost(&b);
        let neighbor = grant(&mut b, "n:0:0");
        receive(&mut b, empty.clone());
        assert!(!b.store.current(&fresh) && b.store.current(&neighbor));
        confirm_watch(&mut b);
        receive(&mut b, next.clone());
        forward(&mut b, detach.clone());
        assert!(!b.store.current(&neighbor));
        assert_eq!(b.tracking.ids, 2);
        forward(&mut b, off);
        assert_eq!(b.tracking.ids, 0);
        check_cost(&b);

        // No continuous observer: neither the event nor the raced snapshot is a baseline.
        forward(&mut b, attach.clone());
        receive(&mut b, next.clone());
        receive(&mut b, snapshot.clone());
        assert!(b.sessions["s"].attached && b.sessions["s"].queued.is_none());
        let stale = grant(&mut b, "m:0:0");
        let full = queue_event("s", json!(vec![json!({"id":"dup"}); MAX_QUEUE]));
        receive(&mut b, full.clone());
        assert!(!b.store.current(&stale));
        check_cost(&b);
        let tail = queue_event("unknown", json!([{"id":"m"}]));
        let frame = inspect(UpMessage::text(tail.to_string()), false).unwrap();
        assert!(matches!(b.apply(frame), Err(InspectError::Limit)));
        check_cost(&b);
        forward(&mut b, detach.clone());
        assert_eq!(receive(&mut b, tail.clone()), tail);
        assert!(!b.sessions.contains_key("unknown"));
        check_cost(&b);
        confirm_watch(&mut b);
        receive(&mut b, full);
        assert_eq!(b.tracking.ids, MAX_QUEUE);
        check_cost(&b);

        // A matching attach, not its request or a same-info event, ends the gap.
        let mut b = bridge(false, false);
        let info = json!({
            "kind":"event", "session_id":"s", "event":{"type":"info", "info":live_info("s")}
        });
        forward(&mut b, attach.clone());
        receive(&mut b, snapshot.clone());
        forward(&mut b, detach);
        receive(&mut b, info.clone());
        assert!(!b.sessions["s"].attached && b.sessions["s"].queued.is_none());
        check_cost(&b);
        // Distinct keys: committing one must not retire another by order alone.
        let signed = grant(&mut b, "m:0:0");
        forward(&mut b, request(3, "pending:0:0"));
        forward(&mut b, request(4, "held:0:0"));
        let pending = b.pending[&3].generation.clone();
        let held = b.pending[&4].generation.clone();
        hold_completion(&mut b, 4);
        forward(&mut b, attach.clone());
        receive(&mut b, denied(2, BUSY));
        assert!(b.store.current(&signed) && b.sessions["s"].queued.is_none());
        forward(&mut b, attach.clone());
        assert!(b.store.current(&signed));
        receive(&mut b, info.clone());
        receive(&mut b, success(5, snapshot["result"].clone())); // wrong id
        assert!(b.sessions["s"].queued.is_none());
        for old in [&signed, &pending, &held] {
            assert!(b.store.current(old));
        }
        assert_eq!(receive(&mut b, snapshot.clone()), snapshot);
        for old in [&signed, &pending, &held] {
            assert!(!b.store.current(old));
        }
        assert!(b.sessions["s"].attached && b.sessions["s"].queued.as_ref().unwrap().is_empty());
        check_cost(&b);
        let replacement = grant(&mut b, "pending:0:0");
        let late = receive(&mut b, answer(3));
        assert_eq!(late["id"], 3);
        assert_eq!(late["code"], UNBOUND);
        let done = read(b.completed().await.unwrap());
        assert_eq!(done["id"], 4);
        assert_eq!(done["code"], UNBOUND);
        assert!(b.store.current(&replacement));
        forward(&mut b, attach.clone());
        receive(&mut b, snapshot.clone());
        assert!(b.store.current(&replacement));
        check_cost(&b);

        // A first baseline need not follow detach or be empty. A watch ACK
        // supplies info, not the queue that was missed before observation.
        for watched in [false, true] {
            let mut b = bridge(false, false);
            receive(&mut b, info.clone());
            let old = grant(&mut b, "m:0:0");
            if watched {
                confirm_watch(&mut b);
            }
            assert!(b.store.current(&old) && b.sessions["s"].queued.is_none());
            forward(&mut b, attach.clone());
            let full = json!({"info":live_info("s"), "queued":[{"id":"n"}]});
            receive(&mut b, success(2, json!({"snapshot":full})));
            assert!(!b.store.current(&old));
            assert_eq!(b.sessions["s"].queued.as_ref().unwrap()[0].id, "n");
            check_cost(&b);

            forward(&mut b, attach.clone());
            receive(&mut b, next.clone());
            let after_event = grant(&mut b, "m:0:0");
            receive(&mut b, snapshot.clone());
            assert!(b.store.current(&after_event));
            assert_eq!(b.tracking.ids, 2);
            check_cost(&b);
        }
    }

    #[tokio::test]
    async fn late_denial_during_scan() {
        let mut b = bridge(false, false);
        let old = grant(&mut b, "m:0:0");
        forward(&mut b, request(2, "m:0:0"));
        forward(&mut b, request(3, "m:0:0"));
        b.pending.get_mut(&3).unwrap().deadline = Instant::now();
        assert_eq!(read(b.completed().await.unwrap())["code"], TIMEOUT);
        let text = format!("{}{}", " ".repeat(70 << 10), denied(3, MISSING));
        let dispatch = b.begin_response(UpMessage::text(text)).unwrap();
        let Dispatch::Inspect {
            message,
            observer_hello,
        } = dispatch
        else {
            panic!("denial bypassed projection");
        };
        let inspected = super::super::slow(move || inspect(message, observer_hello))
            .await
            .unwrap()
            .unwrap();
        // A worker commits while a newer denial is being inspected. Applying
        // it must retire that commit before any completion can be forwarded.
        let request = b.pending.remove(&2).unwrap();
        let msg = UpMessage::text(answer(2).to_string());
        let image = parse_image(2, &msg).unwrap();
        let result = b
            .store
            .prepare_data(&request, &image.mime, &image.data, image.resource)
            .unwrap();
        assert!(!b.store.current(&old));
        assert!(b.store.current(&request.generation));
        b.jobs.spawn(async move { (request, Ok(result)) });
        assert!(b.apply(inspected).unwrap().is_none());
        assert_eq!(read(b.completed().await.unwrap())["code"], UNBOUND);
        assert!(b.discarded.is_empty());
    }

    #[test]
    fn probe_waits_for_all_ordinary_replies_only() {
        let mut b = bridge(false, false);
        forward(&mut b, request(2, "m:0:0"));
        assert!(!b.awaiting_rpc());
        for id in [3, 4] {
            forward(&mut b, json!({"op":"get_config","id":id}));
        }
        for id in [4, 10, 4] {
            receive(&mut b, denied(id, BUSY));
            assert!(b.awaiting_rpc());
        }
        receive(&mut b, denied(3, BUSY));
        assert!(!b.awaiting_rpc());
    }

    #[test]
    fn authentication_and_role_are_both_required() {
        let mut fresh = ImageBridge::new(Arc::new(ImageStore::new()), String::new(), false);
        reject(&mut fresh, request(1, "m:0:0"), UNBOUND);
        forward(&mut fresh, json!({"op":"hello", "id":2}));
        receive(
            &mut fresh,
            json!({"kind":"response", "id":3, "ok":true, "result":{}}),
        );
        reject(&mut fresh, request(4, "m:0:0"), UNBOUND);
        receive(&mut fresh, json!({"kind":"response", "id":2, "ok":false}));
        reject(&mut fresh, request(5, "m:0:0"), UNBOUND);
        let token = UpMessage::text(r#"{"op":"hello","id":6,"token":"wrong-hop"}"#);
        assert!(fresh.request(token).is_err());

        forward(&mut fresh, json!({"op":"hello", "id":7}));
        receive(
            &mut fresh,
            json!({"kind":"response", "id":7, "ok":true, "result":{}}),
        );
        assert!(fresh.scope.is_some() && !fresh.readonly);

        let observer = || ImageBridge::new(Arc::new(ImageStore::new()), String::new(), true);
        let mut waiting = observer();
        for bad in [
            "raw",
            "[]",
            r#"{"op":"hello"}"#,
            r#"{"op":"hello","id":1,"token":"x"}"#,
            r#"{"op":"attach","session_id":"s","id":2}"#,
        ] {
            assert!(
                waiting
                    .request(UpMessage::binary(bad.as_bytes().to_vec()))
                    .is_err()
            );
        }
        forward(&mut waiting, json!({"op":"hello", "id":1}));
        assert!(
            waiting
                .request(UpMessage::text(r#"{"op":"hello","id":2}"#))
                .is_err()
        );
        assert!(waiting.response(UpMessage::binary(vec![1, 2])).is_err());
        for result in [
            json!({}),
            json!({"readonly":false}),
            json!({"readonly":"true"}),
            json!([null, true, null, null, null, null]),
        ] {
            let mut waiting = observer();
            forward(&mut waiting, json!({"op":"hello", "id":1}));
            let reply = json!({"kind":"response", "id":1, "ok":true, "result":result});
            assert!(
                waiting
                    .response(UpMessage::text(reply.to_string()))
                    .is_err()
            );
            assert!(waiting.scope.is_none());
        }

        for (web, upstream) in [(true, true), (false, true)] {
            let mut bridge = bridge(web, upstream);
            let markdown = format!("m:m1:{}", "a".repeat(64));
            reject(&mut bridge, request(2, &markdown), ERR_READ_ONLY);
            reject(&mut bridge, request(3, "m:g:0"), UNBOUND);
            receive(
                &mut bridge,
                json!({
                    "kind":"sessions", "sessions":[{"id":"s", "agent":"a", "cwd":"/", "live":true}],
                }),
            );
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
        assert!(
            bridge
                .request(UpMessage::text(request(2, "m:0:0").to_string()))
                .is_err()
        );
        for id in [2, 3] {
            let msg = UpMessage::binary(serde_json::to_vec(&answer(id)).unwrap());
            assert!(bridge.response(msg).is_err());
        }
        forward(&mut bridge, request(4, "m:0:0"));
        let denied = receive(
            &mut bridge,
            json!({
                "kind":"response", "id":4, "ok":false, "code":"preview_private_path",
                "error":"/private", "result":answer(4)["result"],
            }),
        );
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

    async fn marked_reply(b: &mut ImageBridge, id: u64, marker: Value, slow: bool) -> Value {
        let mut reply = answer(id);
        reply["result"]["resource"] = marker;
        let mut data = serde_json::to_vec(&reply).unwrap();
        if slow {
            data.insert(0, b' ');
        }
        assert_eq!(image_hint(&data), (!slow).then_some(id));
        assert!(b.response(UpMessage::binary(data)).unwrap().is_none());
        let frame = read(b.completed().await.unwrap());
        assert_eq!(frame["id"], id);
        assert!(!frame.to_string().contains("resource"));
        if frame["ok"] == true {
            assert_eq!(frame["result"]["image"].as_object().unwrap().len(), 6);
        }
        frame
    }

    #[tokio::test]
    async fn binary_retry_out_of_order_and_revocation_during_conversion() {
        let mut bridge = bridge(false, false);
        let wire = br#"{"op":"get_\u0069mage","id":2,"session_id":"s","image_id":"m:0:0","web_retry":true,"resource":"original-v1","digest":"ignored"}"#;
        let Direction::Upstream(forwarded) =
            bridge.request(UpMessage::binary(wire.to_vec())).unwrap()
        else {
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
        receive(
            &mut bridge,
            json!({
                "kind":"event", "session_id":"s",
                "event":{"type":"part", "message_id":"m", "index":0},
            }),
        );
        let mut ids = HashSet::new();
        for _ in 0..2 {
            let frame = read(bridge.completed().await.unwrap());
            let id = frame["id"].as_u64().unwrap();
            assert!(ids.insert(id));
            assert!(!frame.to_string().contains("data"));
            match id {
                2 => assert_eq!(frame["code"], UNBOUND),
                3 => assert_eq!(
                    frame["result"]["image"]["scope"].as_str().unwrap().len(),
                    64
                ),
                _ => panic!("wrong RPC id"),
            }
        }
        assert!(
            bridge
                .response(UpMessage::text(answer(3).to_string()))
                .is_err()
        );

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
        assert_eq!(
            receive(&mut bridge, denied(7, ERR_READ_ONLY))["code"],
            UNBOUND
        );
        assert!(bridge.store.current(&newer));

        let uncoded = |id: u64| json!({"kind":"response", "id":id, "ok":false});
        forward(&mut bridge, request(10, "m:0:0"));
        assert_eq!(receive(&mut bridge, uncoded(10))["code"], UNAVAILABLE);
        assert!(bridge.store.current(&newer));
        forward(&mut bridge, request(21, "inline:0:0"));
        forward(&mut bridge, request(22, "inline:0:0"));
        assert_eq!(receive(&mut bridge, uncoded(22))["code"], UNAVAILABLE);
        hold_completion(&mut bridge, 21);
        assert_eq!(read(bridge.completed().await.unwrap())["ok"], true);

        // No grant yet: a newer uncoded failure fences only marked results.
        for slow in [false, true] {
            let key = if slow { "slow:0:0" } else { "fast:0:0" };
            forward(&mut bridge, request(11, key));
            forward(&mut bridge, request(12, key));
            assert_eq!(receive(&mut bridge, uncoded(12))["code"], UNAVAILABLE);
            let stale = marked_reply(&mut bridge, 11, json!("original-v1"), slow).await;
            assert_eq!(stale["code"], UNBOUND);
            forward(&mut bridge, request(13, key));
            let invalid = marked_reply(&mut bridge, 13, Value::Null, slow).await;
            assert_eq!(invalid["code"], INVALID);
        }

        forward(&mut bridge, request(14, "m:0:0"));
        forward(&mut bridge, request(15, "m:0:0"));
        let current = bridge.pending[&15].generation.clone();
        let fast = marked_reply(&mut bridge, 15, json!("original-v1"), false).await;
        assert_eq!(fast["ok"], true);
        assert_eq!(receive(&mut bridge, uncoded(14))["code"], UNBOUND);
        assert!(bridge.store.current(&current));
        forward(&mut bridge, request(16, "n:0:0"));
        let slow = marked_reply(&mut bridge, 16, json!("original-v1"), true).await;
        assert_eq!(slow["ok"], true);
        assert!(fast["result"]["image"]["object"] == slow["result"]["image"]["object"]);
        for code in [BUSY, TIMEOUT] {
            forward(&mut bridge, request(17, "m:0:0"));
            assert_eq!(receive(&mut bridge, denied(17, code))["code"], code);
            assert!(bridge.store.current(&current));
        }
        forward(&mut bridge, request(18, "m:0:0"));
        bridge.pending.get_mut(&18).unwrap().deadline = Instant::now();
        assert_eq!(read(bridge.completed().await.unwrap())["code"], TIMEOUT);
        assert!(bridge.store.current(&current));
        let late = UpMessage::text(uncoded(18).to_string());
        assert!(bridge.response(late).unwrap().is_none());
        assert!(!bridge.store.current(&current));
        assert!(bridge.discarded.is_empty());

        let mut observer = self::bridge(false, true);
        receive(
            &mut observer,
            json!({"kind":"sessions", "sessions":[live_info("s")]}),
        );
        forward(&mut observer, request(19, "m:0:0"));
        let mismatch = marked_reply(&mut observer, 19, json!("original-v1"), false).await;
        assert_eq!(mismatch["code"], ERR_READ_ONLY);
        forward(&mut observer, request(20, "m:0:0"));
        let allowed = marked_reply(&mut observer, 20, json!("observer-v1"), true).await;
        assert_eq!(allowed["ok"], true);
    }

    #[test]
    fn mutations_only_revoke_on_change() {
        let info = json!({"id":"s", "agent":"a", "cwd":"/", "live":true});
        let response =
            |result: Value| json!({"kind":"response", "id":2, "ok":true, "result":result});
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
            (
                "remove_queued",
                event(json!({"type":"queue", "messages":[]})),
            ),
            (
                "remove_queued",
                event(json!({"type":"removed", "message_id":"m"})),
            ),
            ("close", event(json!({"type":"closed"}))),
            (
                "delete",
                json!({"kind":"history_changed", "change":{"kind":"deleted", "session_id":"s"}}),
            ),
        ] {
            let mut b = bridge(false, false);
            confirm_watch(&mut b);
            receive(
                &mut b,
                event(json!({"type":"queue", "messages":[{"id":"m"}]})),
            );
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
            receive(
                &mut b,
                event(json!({"type":"queue", "messages":[{"id":"m"}]})),
            );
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
            receive(
                &mut b,
                json!({"kind":"response", "id":3, "ok":true, "result":{}}),
            );
            assert!(!b.store.current(&old));
            receive(
                &mut b,
                json!({
                    "kind":"response", "id":2, "ok":true, "result":{"snapshot":{"info":info}},
                }),
            );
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
            receive(
                &mut bridge,
                json!({"kind":"event", "session_id":"s", "event":event}),
            );
            assert!(bridge.store.current(&generation));
        }
        forward(&mut bridge, json!({"op":"watch_all", "enabled":false}));
        assert!(!bridge.store.current(&generation));
        forward(&mut bridge, request(3, "m:0:0"));
        receive(
            &mut bridge,
            json!({
                "kind":"sessions", "sessions":[{"id":"s", "agent":"b", "cwd":"/", "live":true}],
            }),
        );
        assert_eq!(receive(&mut bridge, answer(3))["code"], UNBOUND);
        forward(&mut bridge, request(4, "m:0:0"));
        let generation = bridge.pending[&4].generation.clone();
        let store = bridge.store.clone();
        assert!(store.current(&generation));
        drop(bridge);
        assert!(!store.current(&generation));
    }
}
