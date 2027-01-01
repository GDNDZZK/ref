//! Per-tunnel RPC correlation for authorized `get_image` requests.
//! Exchanges upstream base64 image payloads for global `/api/image/v1/{object}` links
//! on a bounded blocking worker pool without blocking ordinary WebSocket frames.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ref_proto::ERR_READ_ONLY;
use serde::de::{Error as _, IgnoredAny, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::{BadFrame, UpMessage};
use crate::image_get::{ImageStore, Link, ResourceVariant};

const MAX_PENDING: usize = 64;
const MAX_CONVERSIONS: usize = 4;
static GLOBAL_CONVERSIONS: Semaphore = Semaphore::const_new(8);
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
    pub(crate) origin: String,
    pub(crate) readonly: bool,
    pub(crate) markdown: bool,
    pub(crate) uploaded_slot: bool,
    pub(crate) retry: bool,
    pub(crate) deadline: Instant,
    pub(crate) closed: CancellationToken,
}

pub(super) enum Direction {
    Upstream(UpMessage),
    Browser(UpMessage),
}

// Borrow identifying fields from client frames instead of materialising prompts or payloads.
#[derive(Deserialize)]
struct Client<'a> {
    id: Option<u64>,
    #[serde(borrow)]
    op: Option<Cow<'a, str>>,
    token: Option<IgnoredAny>,
    #[serde(borrow)]
    session_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    image_id: Option<Cow<'a, str>>,
    web_retry: Option<bool>,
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
    envelope: Option<Envelope>,
}

enum Envelope {
    Response {
        id: Option<u64>,
        ok: Option<bool>,
        code: Option<String>,
        result: Option<Range<usize>>,
        has_image: bool,
    },
    Pass,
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

struct BorrowedStr<'a>(Cow<'a, str>);

impl<'de: 'a, 'a> Deserialize<'de> for BorrowedStr<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Text<'a>(std::marker::PhantomData<&'a str>);
        impl<'de: 'a, 'a> Visitor<'de> for Text<'a> {
            type Value = BorrowedStr<'a>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string")
            }

            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                value: &'de str,
            ) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Borrowed(value)))
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(BorrowedStr(Cow::Owned(value.to_owned())))
            }
        }
        d.deserialize_str(Text(std::marker::PhantomData))
    }
}

fn cap_err<'a>(
    value: Option<BorrowedStr<'a>>,
    max: usize,
) -> Result<Option<Cow<'a, str>>, InspectError> {
    match value {
        Some(s) if s.0.len() > max => Err(InspectError::Limit),
        Some(s) => Ok(Some(s.0)),
        None => Ok(None),
    }
}

#[derive(Deserialize)]
struct Server<'a> {
    #[serde(borrow)]
    kind: Option<BorrowedStr<'a>>,
    id: Option<u64>,
    ok: Option<bool>,
    #[serde(borrow)]
    code: Option<BorrowedStr<'a>>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
}

fn span(base: &str, raw: &RawValue) -> Range<usize> {
    let s = raw.get();
    let start = s.as_ptr() as usize - base.as_ptr() as usize;
    start..start + s.len()
}

fn slice_str(message: &UpMessage, range: Range<usize>) -> Result<&str, InspectError> {
    std::str::from_utf8(payload(message).get(range).ok_or(BadFrame)?).map_err(|_| BadFrame.into())
}

pub(super) fn inspect(message: UpMessage, observer_hello: bool) -> Result<Inspected, InspectError> {
    #[derive(Deserialize)]
    struct HasImage {
        image: Option<IgnoredAny>,
    }
    if !object(&message) {
        // TextDecoder may remove a leading BOM before the page parses the RPC.
        if observer_hello || payload(&message).starts_with(b"\xef\xbb\xbf") {
            return Err(InspectError::BadFrame);
        }
        return Ok(Inspected {
            message,
            envelope: None,
        });
    }
    let text = std::str::from_utf8(payload(&message)).map_err(|_| BadFrame)?;
    let frame: Server<'_> = serde_json::from_str(text)?;
    let kind = cap_err(frame.kind, 256)?;
    let code = cap_err(frame.code, 256)?;
    let (result_span, has_image) = match frame.result {
        Some(raw) => {
            if !raw.get().starts_with('{') {
                return Err(InspectError::BadFrame);
            }
            let probe: HasImage = serde_json::from_str(raw.get())?;
            (Some(span(text, raw)), probe.image.is_some())
        }
        None => (None, false),
    };
    let envelope = match kind.as_deref() {
        Some("response") => Envelope::Response {
            id: frame.id,
            ok: frame.ok,
            code: code.map(Cow::into_owned),
            result: result_span,
            has_image,
        },
        _ if has_image || observer_hello => return Err(InspectError::BadFrame),
        _ => Envelope::Pass,
    };
    Ok(Inspected {
        message,
        envelope: Some(envelope),
    })
}

#[derive(PartialEq, Eq)]
enum Rpc {
    Hello,
    Other,
}

type Conversion = (PendingImage, Result<Link, &'static str>);

pub(super) struct ImageBridge {
    store: Arc<ImageStore>,
    origin: String,
    readonly: bool,
    hello_confirmed: bool,
    // Reserve *all* in-flight ids, including ordinary RPCs that could otherwise be
    // mistaken for a hello or image response.
    ordinary: HashMap<u64, Rpc>,
    pending: HashMap<u64, PendingImage>,
    discarded: HashSet<u64>,
    /// `Some(deadline)` while converting before timeout; `None` once `preview_timeout`
    /// has been emitted and we are only waiting for the worker to exit and free its permit.
    converting: HashMap<u64, Option<Instant>>,
    jobs: JoinSet<Conversion>,
    closed: CancellationToken,
}

impl Drop for ImageBridge {
    fn drop(&mut self) {
        self.closed.cancel();
        self.jobs.abort_all();
    }
}

impl ImageBridge {
    pub(super) fn new(store: Arc<ImageStore>, origin: String, readonly: bool) -> Self {
        Self {
            store,
            origin,
            readonly,
            hello_confirmed: false,
            ordinary: HashMap::new(),
            pending: HashMap::new(),
            discarded: HashSet::new(),
            converting: HashMap::new(),
            jobs: JoinSet::new(),
            closed: CancellationToken::new(),
        }
    }

    // Before hello, readonly is the Web role alone. An observer must not use or
    // see any backend data until that backend has confirmed the same restriction.
    pub(super) fn awaiting_observer_hello(&self) -> bool {
        self.readonly && !self.hello_confirmed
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
        let client: Client<'_> = serde_json::from_str(&text).map_err(|_| BadFrame)?;
        if let Some(id) = client.id
            && (self.ordinary.contains_key(&id)
                || self.pending.contains_key(&id)
                || self.discarded.contains(&id)
                || self.converting.contains_key(&id))
        {
            return Err(BadFrame);
        }
        let op = client.op.as_deref().unwrap_or_default();
        if self.awaiting_observer_hello() && op != "hello" {
            return Err(BadFrame);
        }
        let rpc = match op {
            "hello" => {
                if client.id.is_none()
                    || client.token.is_some()
                    || self.hello_confirmed
                    || self.ordinary.values().any(|rpc| *rpc == Rpc::Hello)
                {
                    return Err(BadFrame);
                }
                Rpc::Hello
            }
            "get_image" => return self.image_request(&client, message.is_binary()),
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

    fn image_request(
        &mut self,
        client: &Client<'_>,
        is_binary: bool,
    ) -> Result<Direction, BadFrame> {
        let id = client.id.ok_or(BadFrame)?;
        let reject = |code| Ok(Direction::Browser(error(id, code)));
        if !self.hello_confirmed {
            return reject(UNBOUND);
        }
        let sid = client.session_id.as_deref().ok_or(BadFrame)?;
        let image_id = client.image_id.as_deref().ok_or(BadFrame)?;
        if sid.is_empty() {
            return reject(UNBOUND);
        }
        if sid.len() > 1024 || image_id.len() > 2048 {
            return reject("preview_limit");
        }
        let (mid, markdown, uploaded_slot) =
            if let Some((mid, _, _)) = ref_proto::parse_markdown_image_id(image_id) {
                if self.readonly {
                    return reject(ERR_READ_ONLY);
                }
                (mid, true, false)
            } else if let Some((mid, _, n)) = ref_proto::parse_image_id(image_id) {
                (mid, false, n == 0)
            } else if let Some((mid, _)) = ref_proto::parse_goal_image_id(image_id) {
                (mid, false, false)
            } else {
                return reject(UNBOUND);
            };
        if mid.is_empty() {
            return reject(UNBOUND);
        }
        if self.pending.len() + self.jobs.len() + self.discarded.len() >= MAX_PENDING {
            return reject(BUSY);
        }
        let request = PendingImage {
            id,
            origin: self.origin.clone(),
            readonly: self.readonly,
            markdown,
            uploaded_slot,
            retry: client.web_retry.unwrap_or(false),
            deadline: Instant::now() + REQUEST_TIMEOUT,
            closed: self.closed.clone(),
        };
        self.pending.insert(id, request);
        // Only forward the actual server RPC. web_retry belongs to this bridge alone.
        let wire = serde_json::json!({
            "id": id, "op": "get_image", "session_id": sid, "image_id": image_id,
        })
        .to_string();
        Ok(Direction::Upstream(if is_binary {
            UpMessage::binary(wire.into_bytes())
        } else {
            UpMessage::text(wire)
        }))
    }

    pub(super) fn begin_response(&mut self, message: UpMessage) -> Result<Dispatch, BadFrame> {
        let observer_hello = self.awaiting_observer_hello();
        // Fast path for get_image responses: hand directly to a blocking worker.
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
        let Inspected { message, envelope } = inspected;
        let Some(envelope) = envelope else {
            return Ok(Some(message));
        };
        if self.awaiting_observer_hello() {
            let Envelope::Response {
                id: Some(id),
                ok: Some(true),
                has_image: false,
                ..
            } = &envelope
            else {
                return Err(InspectError::BadFrame);
            };
            if self.ordinary.get(id) != Some(&Rpc::Hello) {
                return Err(InspectError::BadFrame);
            }
        }
        match envelope {
            Envelope::Pass => Ok(Some(message)),
            Envelope::Response {
                id,
                ok,
                code,
                result,
                has_image,
            } => {
                let id = id.ok_or(BadFrame)?;
                if self.discarded.remove(&id) {
                    return Ok(None);
                }
                if let Some(request) = self.pending.remove(&id) {
                    if ok == Some(true) {
                        return Ok(self.convert(request, message));
                    }
                    let code = if Instant::now() >= request.deadline {
                        TIMEOUT
                    } else if ok == Some(false) {
                        image_code(code.as_deref())
                    } else {
                        UNAVAILABLE
                    };
                    return Ok(Some(error(id, code)));
                }
                if has_image || self.converting.contains_key(&id) {
                    return Err(InspectError::BadFrame);
                }
                let rpc = self.ordinary.remove(&id);
                if rpc == Some(Rpc::Hello) && ok == Some(true) {
                    let raw = slice_str(&message, result.ok_or(BadFrame)?)?;
                    #[derive(Deserialize)]
                    struct HelloReply {
                        readonly: Option<bool>,
                    }
                    let reply: HelloReply = serde_json::from_str(raw)?;
                    if self.readonly && reply.readonly != Some(true) {
                        return Err(InspectError::BadFrame);
                    }
                    self.readonly |= reply.readonly.unwrap_or(false);
                    self.hello_confirmed = true;
                }
                Ok(Some(message))
            }
        }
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

    fn convert(&mut self, request: PendingImage, message: UpMessage) -> Option<UpMessage> {
        let id = request.id;
        if Instant::now() >= request.deadline {
            return Some(error(id, TIMEOUT));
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
        self.converting.insert(id, Some(request.deadline));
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

    fn nearest_deadline(&self) -> Option<(Instant, u64)> {
        self.pending
            .values()
            .map(|r| (r.deadline, r.id))
            .chain(
                self.converting
                    .iter()
                    .filter_map(|(&id, deadline)| deadline.map(|d| (d, id))),
            )
            .min()
    }

    // Cancellation-safe in select!: pending timeouts move to discarded, converting timeouts
    // emit preview_timeout once and silently reap the late worker when it finishes.
    pub(super) async fn completed(&mut self) -> Result<UpMessage, BadFrame> {
        loop {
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
                    if self.pending.remove(&id).is_some() {
                        self.discarded.insert(id);
                        return Ok(error(id, TIMEOUT));
                    }
                    if let Some(deadline) = self.converting.get_mut(&id)
                        && deadline.take().is_some()
                    {
                        return Ok(error(id, TIMEOUT));
                    }
                }
                done = self.jobs.join_next(), if !self.jobs.is_empty() => {
                    let (request, result) = done.ok_or(BadFrame)?.map_err(|_| BadFrame)?;
                    let id = request.id;
                    let timed_out = matches!(self.converting.remove(&id), Some(None));
                    if timed_out {
                        continue;
                    }
                    if Instant::now() >= request.deadline {
                        return Ok(error(id, TIMEOUT));
                    }
                    return Ok(match result {
                        Ok(link) => UpMessage::text(serde_json::json!({
                            "kind": "response", "id": id, "ok": true, "result": { "image": link },
                        }).to_string()),
                        Err(code) => error(id, code),
                    });
                }
            }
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
            "kind": "response", "id": id, "ok": true,
            "result": {
                "image": {
                    "mime": "image/gif",
                    "data": "R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==",
                }
            },
        })
    }

    fn success(id: u64, result: Value) -> Value {
        json!({"kind":"response", "id":id, "ok":true, "result":result})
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

    // The worker drops its input after prepare_data, before returning its permit.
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
    ) -> (mpsc::Sender<()>, oneshot::Receiver<bool>) {
        forward(b, request(id, key));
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
        (release, departed)
    }

    // Called from tunnel.rs's isolated saturated_pump test.
    pub(in crate::tunnel) async fn real_conversion_slots() {
        let store = Arc::new(ImageStore::new());
        let open = || {
            let mut b = ImageBridge::new(store.clone(), "http://localhost".into(), false);
            forward(&mut b, json!({"id":1, "op":"hello", "token":null}));
            let hello = success(1, json!({"readonly":false}));
            assert!(receive(&mut b, hello.clone()) == hello);
            assert!(b.hello_confirmed);
            b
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
            failed(receive(b, answer(id)), id, BUSY);
        };
        let link = |reply: UpMessage, id: u64| {
            let frame = read(reply);
            let image = &frame["result"]["image"];
            for field in ["object", "bind"] {
                let hex = image[field].as_str().unwrap();
                assert_eq!(hex.len(), 64);
                assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
            }
            let expected = json!({"image":{
                "object":image["object"], "bind":image["bind"],
                "mime":"image/gif", "size":34, "stable":true,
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

        // Per-bridge cap (4) and global cap (8) work without blocking ordinary RPCs.
        assert_eq!(MAX_CONVERSIONS, 4);
        assert_eq!(GLOBAL_CONVERSIONS.available_permits(), 8);
        let (mut a, mut b, mut d) = (open(), open(), open());
        let (send_a1, left_a1) = park_conversion(&mut a, 11, "a1:0:0").await;
        let (send_a2, left_a2) = park_conversion(&mut a, 12, "a2:0:0").await;
        let (send_a3, left_a3) = park_conversion(&mut a, 13, "a3:0:0").await;
        let (send_a4, left_a4) = park_conversion(&mut a, 14, "a4:0:0").await;
        assert_eq!(GLOBAL_CONVERSIONS.available_permits(), 4);
        busy(&mut a, 15, "a5:0:0");

        let (send_b1, left_b1) = park_conversion(&mut b, 21, "b1:0:0").await;
        let (send_b2, left_b2) = park_conversion(&mut b, 22, "b2:0:0").await;
        let (send_b3, left_b3) = park_conversion(&mut b, 23, "b3:0:0").await;
        let (send_b4, left_b4) = park_conversion(&mut b, 24, "b4:0:0").await;
        assert_eq!(GLOBAL_CONVERSIONS.available_permits(), 0);
        busy(&mut d, 31, "d1:0:0");

        // Ordinary RPC passes untouched even while conversion slots are saturated.
        forward(&mut d, json!({"id":32, "op":"ping"}));
        let pong = UpMessage::text(success(32, json!({})).to_string());
        assert!(d.response(pong.clone()).unwrap() == Some(pong));

        // Oversized markdown payload is rejected before conversion.
        const MD_PLUS_ONE: usize = 27_966_124 + 1;
        forward(&mut d, request(34, &format!("md:m0:{}", "a".repeat(64))));
        let mut over = Vec::with_capacity(MD_PLUS_ONE);
        serde_json::to_writer(&mut over, &answer(34)).unwrap();
        over.resize(MD_PLUS_ONE, b' ');
        let over = UpMessage::binary(over);
        let Dispatch::Done(Some(reply)) = d.begin_response(over).unwrap() else {
            panic!("oversized image reached conversion");
        };
        failed(read(reply), 34, "preview_limit");

        for (send, left) in [
            (send_a1, left_a1),
            (send_a2, left_a2),
            (send_a3, left_a3),
            (send_a4, left_a4),
            (send_b1, left_b1),
            (send_b2, left_b2),
            (send_b3, left_b3),
            (send_b4, left_b4),
        ] {
            release(send, left).await;
        }
        let mut seen = HashSet::new();
        for _ in 0..4 {
            let reply = b.completed().await.unwrap();
            let parsed = read(reply.clone());
            let actual_id = parsed["id"].as_u64().unwrap();
            assert!([21, 22, 23, 24].contains(&actual_id));
            assert!(seen.insert(actual_id));
            link(reply, actual_id);
        }
        drop((a, b, d));
        let all = GLOBAL_CONVERSIONS.acquire_many(8).await.unwrap();
        assert!(GLOBAL_CONVERSIONS.try_acquire().is_err());
        drop(all);
    }

    #[tokio::test]
    async fn pending_and_converting_timeouts_emit_once_and_keep_tunnel_alive() {
        let mut b = bridge(false, false);

        let (release_slow, left_slow) = park_conversion(&mut b, 50, "slow:0:0").await;
        b.converting.insert(50, Some(Instant::now()));
        let timed_out = read(b.completed().await.unwrap());
        assert_eq!(timed_out["id"], 50);
        assert_eq!(timed_out["ok"], false);
        assert_eq!(timed_out["code"], TIMEOUT);
        assert!(b.nearest_deadline().is_none());
        assert!(b.converting.contains_key(&50));
        assert!(
            b.request(UpMessage::text(r#"{"id":50,"op":"ping"}"#))
                .is_err()
        );

        // completed() silently reaps timed-out 50 without a second reply, then returns 51.
        release_slow.send(()).unwrap();
        assert!(left_slow.await.unwrap());
        let deadline = Instant::now() + Duration::from_secs(5);
        while b.converting.contains_key(&50) {
            assert!(Instant::now() < deadline, "timed-out 50 was not reaped");
            let waited = tokio::time::timeout(Duration::from_millis(10), b.completed()).await;
            assert!(waited.is_err(), "timed-out 50 emitted a second reply");
        }
        forward(&mut b, request(51, "fast:0:0"));
        let fast_wire = UpMessage::binary(serde_json::to_vec(&answer(51)).unwrap());
        assert!(matches!(
            b.begin_response(fast_wire),
            Ok(Dispatch::Done(None))
        ));
        let next = read(b.completed().await.unwrap());
        assert_eq!(next["id"], 51);
        assert_eq!(next["ok"], true);
        assert!(b.converting.is_empty());

        // Pending timeout moves id to discarded; late reply is dropped cleanly.
        for id in 200..200 + MAX_PENDING as u64 {
            forward(&mut b, request(id, "m:1:0"));
        }
        reject(&mut b, request(500, "m:2:0"), BUSY);
        for id in 200..200 + MAX_PENDING as u64 {
            b.pending.get_mut(&id).unwrap().deadline = Instant::now();
            let reply = read(b.completed().await.unwrap());
            assert_eq!(reply["id"], id);
            assert_eq!(reply["code"], TIMEOUT);
        }
        assert_eq!(b.discarded.len(), MAX_PENDING);
        reject(&mut b, request(501, "m:2:0"), BUSY);
        let late = UpMessage::text(answer(200).to_string());
        assert!(b.response(late).unwrap().is_none());
        assert_eq!(b.discarded.len(), MAX_PENDING - 1);
        forward(&mut b, request(501, "m:2:0"));
    }

    #[test]
    fn parse_image_and_observer_hello_gating() {
        let text = answer(2).to_string();
        let plain = UpMessage::text(text.clone());
        let borrowed = parse_image(2, &plain).unwrap();
        assert!(matches!(borrowed.data, Cow::Borrowed(_)));
        assert!(borrowed.resource.is_none());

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
            assert_eq!(parsed.resource, Some(variant));
        }
        for bad in ["null", "true", "{}", r#""""#, r#""Original-v1""#] {
            assert!(matches!(parse_image(2, &marked(bad)), Err(INVALID)));
        }
        for bad in [
            format!("\u{feff}{text}"),
            r#"{"kind":"response","result":[null,true]}"#.to_owned(),
        ] {
            assert!(matches!(
                inspect(UpMessage::text(bad), false),
                Err(InspectError::BadFrame)
            ));
        }

        // Observer cannot send non-hello before confirmed readonly hello, nor markdown preview.
        let mut obs =
            ImageBridge::new(Arc::new(ImageStore::new()), "http://localhost".into(), true);
        assert!(obs.awaiting_observer_hello());
        assert!(
            obs.request(UpMessage::text(r#"{"id":2,"op":"ping"}"#))
                .is_err()
        );
        forward(&mut obs, json!({"id":1, "op":"hello", "token":null}));
        let bad_hello = UpMessage::text(
            json!({"kind":"response","id":1,"ok":true,"result":{"readonly":false}}).to_string(),
        );
        assert!(obs.response(bad_hello).is_err());

        let mut obs = bridge(true, true);
        assert!(!obs.awaiting_observer_hello());
        reject(
            &mut obs,
            request(2, &format!("m:m0:{}", "a".repeat(64))),
            ERR_READ_ONLY,
        );
        // Non-image event frames pass straight through without touching ImageStore.
        let event = json!({"kind":"event","session_id":"s","event":{"type":"delta","text":"hi"}});
        assert_eq!(receive(&mut obs, event.clone()), event);
    }
}
