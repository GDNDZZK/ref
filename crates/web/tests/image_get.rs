//! Browser-like sealed control channel, private upstream, real ref-web HTTP listener.

mod common;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use common::*;
use futures_util::future::join_all;
use futures_util::{SinkExt as _, StreamExt as _};
use ref_server::Hub;
use ref_server::session::{Session, user_message};
use reqwest::{RequestBuilder, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
#[cfg(target_os = "linux")]
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const GIF: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\
    \0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
const STORED: &str = "message:0:0";
const GOAL: &str = "message:g:0";

fn markdown() -> String {
    format!("message:m0:{}", "a".repeat(64))
}

async fn start(env: &Env, options: &[&str]) -> (Web, TcpListener) {
    let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut args = vec!["--server", &url];
    args.extend_from_slice(options);
    (env.start(&args).await, listener)
}

struct Tab {
    page: Channel,
    backend: Ws,
}

fn same_image_session(frame: &Value, upstream: &Value) -> bool {
    let Some(sid) = frame.get("session_id").and_then(Value::as_str) else {
        return false;
    };
    !sid.is_empty() && upstream.get("session_id").and_then(Value::as_str) == Some(sid)
}

impl Tab {
    async fn open(web: &Web, listener: &TcpListener, explicit: bool) -> Self {
        Self::open_with_config(web, listener, explicit, None).await
    }

    async fn open_with_config(
        web: &Web,
        listener: &TcpListener,
        explicit: bool,
        config: Option<WebSocketConfig>,
    ) -> Self {
        let accept = async {
            let stream = listener.accept().await.unwrap().0;
            tokio_tungstenite::accept_async(TestStream::Plain(stream))
                .await
                .unwrap()
        };
        let sign_in = async {
            let ws = web
                .try_ws_with_config(Some(web.origin()), None, config)
                .await
                .unwrap();
            if !explicit {
                return Channel::sign_in(ws, &web.key).await.unwrap();
            }
            let url = format!("ws://{}/", listener.local_addr().unwrap());
            let mut page = Channel::sign_in_only(ws, &web.key).await.unwrap();
            page.connect_upstream("explicit", Some(&url), None)
                .await
                .unwrap();
            page
        };
        let (page, backend) = tokio::join!(sign_in, tokio::time::timeout(STEP_TIMEOUT, accept));
        assert_eq!(page.info["image_get_v1"], true);
        let mut tab = Self {
            page,
            backend: backend.unwrap(),
        };
        tab.request(json!({
            "op":"hello", "id":1, "client":"web", "version":ref_proto::PROTOCOL_VERSION,
            "cwd":"/", "token":null
        }))
        .await;
        tab.send(json!({"kind":"response","id":1,"ok":true,"result":{}}))
            .await;
        assert_eq!(tab.receive().await["ok"], true);
        tab
    }

    async fn request(&mut self, frame: Value) {
        self.page.send_text(&frame.to_string()).await;
        let upstream: Value = serde_json::from_str(&next_text(&mut self.backend).await).unwrap();
        assert_eq!(upstream["id"], frame["id"]);
        assert_eq!(upstream["op"], frame["op"]);
        assert_eq!(upstream["image_id"], frame["image_id"]);
        assert!(upstream.get("web_retry").is_none());
        if frame["op"] == "get_image" {
            assert!(
                same_image_session(&frame, &upstream),
                "upstream image session mismatch"
            );
        }
    }

    async fn ask(&mut self, id: u64, image: &str, retry: bool) {
        let mut request = json!({
            "op":"get_image", "id":id, "session_id":"session", "image_id":image
        });
        if retry {
            request["web_retry"] = true.into();
        }
        self.request(request).await;
    }

    async fn send(&mut self, frame: Value) {
        self.backend
            .send(Message::text(frame.to_string()))
            .await
            .unwrap();
    }

    async fn answer(&mut self, id: u64, bytes: &[u8]) {
        self.send(json!({
            "kind":"response", "id":id, "ok":true,
            "result":{"image":{"mime":"image/gif", "data":STANDARD.encode(bytes)}}
        }))
        .await;
    }

    async fn reject(&mut self, id: u64, code: &str, expected: &str) {
        self.send(json!({
            "kind":"response", "id":id, "ok":false,
            "code":code, "error":"sensitive-source-path"
        }))
        .await;
        let denied = self.receive().await;
        assert_eq!(denied["id"], id);
        assert_eq!(denied["ok"], false);
        assert_eq!(denied["code"], expected);
        assert!(denied["result"].is_null());
        assert!(!denied.to_string().contains("sensitive-source-path"));
    }

    async fn receive(&mut self) -> Value {
        let text = self.page.next_text().await;
        assert!(!text.contains("\"data\""));
        assert!(!text.contains(&STANDARD.encode(GIF)));
        serde_json::from_str(&text).unwrap()
    }

    async fn link(&mut self, id: u64, image: &str, bytes: &[u8], retry: bool) -> Link {
        self.ask(id, image, retry).await;
        self.answer(id, bytes).await;
        self.receive_link(id, bytes.len()).await
    }

    async fn resource(&mut self, id: u64, sid: &str, bytes: &[u8], retry: bool) -> Link {
        let mut frame = json!({
            "op":"get_image", "id":id, "session_id":sid, "image_id":STORED
        });
        if retry {
            frame["web_retry"] = true.into();
        }
        self.request(frame).await;
        self.send(json!({
            "kind":"response", "id":id, "ok":true,
            "result":{
                "image":{"mime":"image/gif", "data":STANDARD.encode(bytes)},
                "resource":"original-v1"
            }
        }))
        .await;
        self.receive_link(id, bytes.len()).await
    }

    async fn remove_stored(&mut self, sid: &str) {
        let removed = json!({
            "kind":"event", "session_id":sid,
            "event":{"type":"removed", "message_id":"message"}
        });
        self.send(removed.clone()).await;
        assert!(self.receive().await == removed, "missing removal event");
    }

    async fn receive_link(&mut self, id: u64, size: usize) -> Link {
        let frame = self.receive().await;
        assert_eq!(frame["id"], id);
        assert_eq!(frame["ok"], true);
        Link::from_result(&frame["result"], size)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    scope: String,
    object: String,
    bind: String,
    size: usize,
    ttl_ms: u64,
    mime: String,
}

impl Link {
    fn from_result(result: &Value, size: usize) -> Self {
        assert_eq!(result.as_object().unwrap().len(), 1);
        let link: Self = serde_json::from_value(result["image"].clone())
            .unwrap_or_else(|_| panic!("invalid image link"));
        for hex in [&link.scope, &link.object, &link.bind] {
            assert_eq!(hex.len(), 64);
            assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        }
        assert!(link.mime == "image/gif");
        assert_eq!(link.size, size);
        assert!((1..=30_000).contains(&link.ttl_ms));
        link
    }

    fn path(&self) -> String {
        format!("/api/image/v1/{}/{}", self.scope, self.object)
    }

    fn binding(&self, web: &Web) -> String {
        web.url(&format!("/api/image/v1/{}/bind", self.scope))
    }

    fn post(&self, web: &Web) -> RequestBuilder {
        web.http
            .post(self.binding(web))
            .header("Origin", web.origin())
            .header("X-Forwarded-Proto", if web.tls { "http" } else { "https" })
            .json(&json!({"bind": self.bind}))
    }

    async fn bind(&self, web: &Web) -> String {
        let response = self
            .post(web)
            .send()
            .await
            .unwrap_or_else(|_| panic!("bind failed"));
        assert_eq!(response.status(), 204);
        let headers = response.headers();
        assert_eq!(headers["cache-control"], "no-store");
        assert!(!headers.contains_key("access-control-allow-origin"));
        let set = headers["set-cookie"].to_str().unwrap();
        let pair = set.split(';').next().unwrap();
        let value = pair
            .strip_prefix(&format!("ref_img_{}=", self.scope))
            .unwrap();
        assert_eq!(value.len(), 64);
        assert!(value != self.bind);
        assert!(set.contains(&format!("; Path=/api/image/v1/{}/;", self.scope)));
        for flag in ["HttpOnly", "SameSite=Strict", "Max-Age=120"] {
            assert!(set.split("; ").any(|s| s == flag));
        }
        assert_eq!(set.contains("; Secure"), web.tls);
        assert!(!set.to_ascii_lowercase().contains("domain="));
        pair.to_owned()
    }

    fn get(&self, web: &Web, cookie: &str) -> RequestBuilder {
        web.http.get(web.url(&self.path())).header("Cookie", cookie)
    }
}

async fn deny(req: RequestBuilder) {
    let response = req
        .send()
        .await
        .unwrap_or_else(|_| panic!("denial request failed"));
    assert_eq!(response.status(), 404);
    let headers = response.headers();
    assert_eq!(headers["cache-control"], "no-store");
    for forbidden in [
        "etag",
        "set-cookie",
        "location",
        "access-control-allow-origin",
    ] {
        assert!(!headers.contains_key(forbidden));
    }
    let body = response
        .bytes()
        .await
        .unwrap_or_else(|_| panic!("denial read failed"));
    assert!(body.is_empty());
}

fn cache_headers(response: &Response) -> String {
    checked_headers(response, false)
}

fn checked_headers(response: &Response, stable: bool) -> String {
    let headers = response.headers();
    let policy = if stable {
        "private, max-age=604800, immutable"
    } else {
        "private, no-cache, must-revalidate"
    };
    assert_eq!(headers.get_all("cache-control").iter().count(), 1);
    assert!(
        headers["cache-control"] == policy,
        "wrong image cache policy"
    );
    assert_eq!(headers.get_all("vary").iter().count(), 1);
    assert_eq!(headers["vary"], "Cookie");
    assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(!headers.contains_key("access-control-allow-origin"));
    assert_eq!(headers.get_all("etag").iter().count(), 1);
    let tag = headers["etag"].to_str().unwrap();
    assert!(tag.starts_with('"') && tag.ends_with('"'));
    assert_eq!(tag.len(), 66);
    assert!(
        tag[1..65]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );
    tag.to_owned()
}

async fn first(req: RequestBuilder, bytes: &[u8]) -> String {
    let response = req
        .send()
        .await
        .unwrap_or_else(|_| panic!("image GET failed"));
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "image/gif");
    assert_eq!(response.content_length(), Some(bytes.len() as u64));
    let tag = cache_headers(&response);
    let body = response
        .bytes()
        .await
        .unwrap_or_else(|_| panic!("image read failed"));
    assert!(
        body.as_ref() == bytes,
        "image mismatch: received {} bytes, expected {}",
        body.len(),
        bytes.len()
    );
    tag
}

async fn revalidate(req: RequestBuilder, tag: &str) {
    let response = req
        .header("If-None-Match", tag)
        .send()
        .await
        .unwrap_or_else(|_| panic!("revalidation failed"));
    assert_eq!(response.status(), 304);
    assert!(cache_headers(&response) == tag);
    let body = response
        .bytes()
        .await
        .unwrap_or_else(|_| panic!("revalidation read failed"));
    assert!(body.is_empty());
}

async fn resource_get(req: RequestBuilder, expected: &[u8], tag: Option<&str>) -> String {
    let req = match tag {
        Some(tag) => req.header("If-None-Match", tag),
        None => req,
    };
    let response = req
        .send()
        .await
        .unwrap_or_else(|_| panic!("resource GET failed"));
    if tag.is_some() {
        assert_eq!(response.status(), 304);
    } else {
        assert_eq!(response.status(), 200);
        assert!(response.headers()["content-type"] == "image/gif");
        assert_eq!(response.content_length(), Some(expected.len() as u64));
    }
    let actual = checked_headers(&response, true);
    let body = response
        .bytes()
        .await
        .unwrap_or_else(|_| panic!("resource read failed"));
    if let Some(tag) = tag {
        assert!(actual == tag, "resource validator changed on 304");
        assert!(body.is_empty(), "unexpected resource body on 304");
    } else {
        assert!(body.as_ref() == expected, "resource body mismatch");
    }
    actual
}

const MAX_MESSAGE: usize = 128 << 20;
static LARGE_CASE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// A ready future can win timeout_at even when a synchronous step ran late.
async fn before<T>(end: Instant, work: impl std::future::Future<Output = T>) -> T {
    assert!(Instant::now() < end, "step started late");
    let value = tokio::time::timeout_at(end.into(), work).await.unwrap();
    assert!(Instant::now() < end, "step finished late");
    value
}

fn wide_window() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_frame_size(Some(MAX_MESSAGE + channel::TAG_LEN))
        .max_message_size(Some(MAX_MESSAGE + channel::TAG_LEN))
}

fn sized(prefix: &str, suffix: &str, len: usize) -> String {
    let mut text = String::with_capacity(len);
    text.push_str(prefix);
    text.extend(std::iter::repeat_n('a', len - prefix.len() - suffix.len()));
    text.push_str(suffix);
    text
}

async fn unchanged(tab: &mut Tab, text: String, binary: bool) {
    let msg = if binary {
        Message::binary(text.as_bytes().to_vec())
    } else {
        Message::text(text.clone())
    };
    tab.backend.send(msg).await.unwrap();
    match tab.page.next_event().await {
        Event::Text(data) if !binary => assert!(data == text),
        Event::Binary(data) if binary => assert!(data == text.as_bytes()),
        _ => panic!("frame was lost or changed kind"),
    }
}

type Reader = tokio::io::BufReader<tokio::net::TcpStream>;

// Bound what TCP can receive while paused. This says nothing about how
// many copies HTTP made or when the last ChargedBytes owner was released.
async fn stalled_get(web: &Web, link: &Link, cookie: &str, tag: &str) -> Reader {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _};

    const WINDOW: u32 = 64 << 10;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(WINDOW).unwrap();
    assert!((socket.recv_buffer_size().unwrap() as usize) < link.size / 2);
    let addr = (std::net::Ipv4Addr::LOCALHOST, web.port).into();
    let mut stream = socket.connect(addr).await.unwrap();
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {LOOPBACK}:{}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
        link.path(),
        web.port
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reader = Reader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut head).await.unwrap() > 0);
        assert!(head.len() < WINDOW as usize);
    }
    let mut lines = head.lines();
    let status = lines.next().unwrap().split_whitespace().nth(1).unwrap();
    assert_eq!(status, reqwest::StatusCode::OK.as_str());
    let headers: Vec<_> = lines.filter_map(|s| s.split_once(": ")).collect();
    let value = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .unwrap()
            .1
    };
    assert!(value("etag") == tag);
    assert_eq!(value("content-length").parse::<usize>().unwrap(), link.size);
    let mut prefix = [0; GIF.len()];
    reader.read_exact(&mut prefix).await.unwrap();
    assert!(prefix == GIF);
    reader
}

async fn disconnect(mut tab: Tab) {
    tab.page.ws.close(None).await.unwrap();
    // Upstream close follows scope destruction, not necessarily active permit return.
    assert!(matches!(
        next_message(&mut tab.backend).await,
        Message::Close(_)
    ));
}

async fn idle_until(tab: &mut Tab, deadline: tokio::time::Instant) {
    while tokio::time::Instant::now() < deadline {
        let tick = tokio::time::Instant::now() + STEP_TIMEOUT;
        tokio::time::sleep_until(tick.min(deadline)).await;
        small_rpc(tab).await;
    }
}

async fn expect_full(web: &Web, listener: &TcpListener) {
    let end = Instant::now() + STEP_TIMEOUT;
    let ws = before(end, web.ws()).await;
    let mut extra = before(end, Channel::sign_in_only(ws, &web.key))
        .await
        .unwrap();
    assert_eq!(extra.info["channel_control"], true);
    // No connect_upstream. Don't skip even a control frame after sealed frame 0.
    let first = before(end, next_message(&mut extra.ws)).await;
    assert!(matches!(first, Message::Close(Some(c))
        if u16::from(c.code) == 4429 && c.reason.as_str() == "bridge busy"));
    let settle = Instant::now() + Duration::from_millis(400);
    assert!(settle < end);
    let accept = tokio::time::timeout_at(settle.into(), listener.accept());
    assert!(before(end, accept).await.is_err());
    assert!((settle..end).contains(&Instant::now()));
}

async fn replace_while_stalled(web: &Web, listener: &TcpListener, image: &[u8], resume: bool) {
    use tokio::io::AsyncReadExt as _;

    const LEASE: Duration = Duration::from_secs(30);
    const LATE: Duration = Duration::from_secs(3);

    fn probe(data: &[u8]) -> bool {
        <[u8; 8]>::try_from(data).is_ok_and(|bytes| u64::from_be_bytes(bytes) != 0)
    }

    // Stop idle reads at handoff. Any in-flight Pong must finish under both
    // its own flush timeout and the business deadline before socket reuse.
    async fn driving<T>(
        tabs: &mut [Tab],
        both: bool,
        work: impl std::future::Future<Output = T>,
        limit: impl FnOnce(&T) -> Instant,
    ) -> T {
        let active = !tabs.is_empty();
        let done = tokio_util::sync::CancellationToken::new();
        let sockets = tabs.iter_mut().flat_map(|tab| {
            std::iter::once((&mut tab.page.ws, false))
                .chain(both.then_some((&mut tab.backend, true)))
        });
        let live = sockets.map(|(ws, upstream)| {
            let done = &done;
            async move {
                loop {
                    let msg = tokio::select! {
                        biased;
                        _ = done.cancelled() => return,
                        msg = ws.next() => msg.unwrap().unwrap(),
                    };
                    let Message::Ping(data) = msg else {
                        panic!("unexpected idle frame")
                    };
                    assert!(if upstream {
                        probe(&data)
                    } else {
                        data.is_empty()
                    });
                    before(Instant::now() + STEP_TIMEOUT, ws.flush())
                        .await
                        .unwrap();
                }
            }
        });
        let readers = join_all(live);
        tokio::pin!(readers);
        let result = tokio::select! {
            result = work => result,
            _ = &mut readers, if active => panic!("idle readers exited before handoff"),
        };
        let end = limit(&result);
        done.cancel();
        before(end, readers).await;
        result
    }

    let mut peers = Vec::new();
    let mut tab = loop {
        let end = Instant::now() + STEP_TIMEOUT;
        let open = async {
            let mut tab = before(end, Tab::open(web, listener, false)).await;
            before(end, small_rpc(&mut tab)).await;
            tab
        };
        let tab = before(end, driving(&mut peers, true, open, |_| end)).await;
        if !resume || peers.len() == 15 {
            break tab;
        }
        peers.push(tab);
    };
    assert_eq!(peers.len(), if resume { 15 } else { 0 });

    let replace = async {
        let end = Instant::now() + STEP_TIMEOUT;
        let anchor = before(end, tab.link(2, GOAL, GIF, false)).await;
        assert_eq!(anchor.ttl_ms, 30_000);
        let cookie = before(end, anchor.bind(web)).await;
        let a = Instant::now();
        let end = a + STEP_TIMEOUT;
        let old = before(end, tab.link(3, STORED, image, false)).await;
        assert_eq!(old.ttl_ms, 30_000);
        let tag = before(end, first(old.get(web, &cookie), image)).await;
        let reader = before(end, stalled_get(web, &old, &cookie, &tag)).await;
        before(end, revalidate(old.get(web, &cookie), &tag)).await;
        let b = Instant::now();
        assert!(b < end);
        if resume {
            before(end, expect_full(web, listener)).await;
            before(end, tab.ask(4, STORED, false)).await;
            before(
                end,
                tab.reject(4, "attachment_missing", "attachment_missing"),
            )
            .await;
            before(end, revoked(web, &old, &cookie, &tag)).await;
        } else {
            // Issuance is between a and b. HTTP doesn't renew this lease.
            // Bound it from both sides without trusting the advertised lifetime.
            let expires = b + LEASE;
            let wait = async |at: Instant| {
                tokio::time::sleep_until(at.into()).await;
                assert!(Instant::now() >= at);
            };
            let heartbeat = async {
                for seconds in [10, 20, 30] {
                    let at = b + Duration::from_secs(seconds);
                    let end = (at + STEP_TIMEOUT).min(expires + LATE);
                    let tabs = std::slice::from_mut(&mut tab);
                    before(end, driving(tabs, true, wait(at), |_| end)).await;
                    before(end, small_rpc(&mut tab)).await;
                }
            };
            let still_live = async {
                let end = a + LEASE;
                before(end, wait(end - LATE)).await;
                before(end, revalidate(old.get(web, &cookie), &tag)).await;
                eprintln!("pre-expiry 304 ms={}", a.elapsed().as_millis());
            };
            tokio::join!(heartbeat, still_live);
            let check = Instant::now();
            assert!((expires..expires + LATE).contains(&check));
            // The unused bind also expired; its 404 here cannot prove revocation.
            before(check + STEP_TIMEOUT, revoked(web, &old, &cookie, &tag)).await;
            eprintln!("expiry check ms={}", (check - b).as_millis());
        }

        let issued = Instant::now();
        let end = issued + STEP_TIMEOUT;
        let fresh = before(end, tab.link(5, STORED, GIF, true)).await;
        assert_eq!(fresh.ttl_ms, 30_000);
        assert!(fresh.object != old.object);
        let fresh_tag = before(end, first(fresh.get(web, &cookie), GIF)).await;
        assert!(fresh_tag != tag);
        before(end, disconnect(tab)).await;
        before(end, revoked(web, &fresh, &cookie, &fresh_tag)).await;

        // A Close does not promise a returned permit. Try one replacement once.
        let open = Instant::now() + STEP_TIMEOUT;
        let mut next = before(open, Tab::open(web, listener, false)).await;
        // Freeze distinct, equally sized originals before requesting either link.
        let stored = GIF;
        let new_image = queued_gif();
        assert!(!new_image.is_empty() && new_image.len() == stored.len() && new_image != stored);
        let tail = Instant::now();
        let end = tail + STEP_TIMEOUT;
        let same = before(end, next.link(2, STORED, stored, false)).await;
        assert_eq!(same.ttl_ms, 30_000);
        let requested = Instant::now();
        let other = before(end, next.link(3, "new:0:0", &new_image, false)).await;
        assert_eq!(other.ttl_ms, 30_000);
        assert!(same.scope != old.scope && other.scope == same.scope);
        assert!(same.object != other.object);
        let new_cookie = before(end, same.bind(web)).await;
        let same_tag = before(end, first(same.get(web, &new_cookie), stored)).await;
        let other_tag = before(end, first(other.get(web, &new_cookie), &new_image)).await;
        assert!(same_tag != other_tag);
        before(end, revoked(web, &old, &cookie, &tag)).await;
        let stale = old
            .get(web, &new_cookie)
            .header("If-None-Match", tag.as_str());
        before(end, deny(stale)).await;
        (end, next, requested, other, new_cookie, other_tag, reader)
    };
    let (end, mut next, requested, other, new_cookie, other_tag, mut reader) =
        driving(&mut peers, true, replace, |r| r.0).await;
    assert!(Instant::now() < end);
    if resume {
        // At most one already outstanding probe before each FIFO request.
        // An ordinary pending id suspends probing; its reply resets the probe.
        let checks = peers.iter_mut().map(|peer| async move {
            let ping = json!({"id":91,"op":"ping"});
            let wire = peer
                .page
                .seal(channel::Kind::Text, ping.to_string().as_bytes());
            before(end, peer.page.ws.send(Message::binary(wire)))
                .await
                .unwrap();
            let mut msg = before(end, next_message(&mut peer.backend)).await;
            if let Message::Ping(data) = &msg {
                assert!(probe(data));
                before(end, peer.backend.flush()).await.unwrap();
                msg = before(end, next_message(&mut peer.backend)).await;
            }
            let Message::Text(text) = msg else {
                panic!("missing neighbor RPC")
            };
            assert!(history_json(&text).as_ref() == Some(&ping));
            let reply = json!({"kind":"response","id":91,"ok":true,"result":{}});
            before(end, peer.send(reply.clone())).await;
            let text = before(end, peer.page.next_text()).await;
            assert!(history_json(&text).as_ref() == Some(&reply));
            before(end, peer.page.ws.flush()).await.unwrap();
        });
        before(end, join_all(checks)).await;
    }

    // The independent page ticker can still fire. Never touch the upstream
    // again before disconnect's first-frame check, including while reading HTTP.
    let finish = async {
        if resume {
            before(end, expect_full(web, listener)).await;
            let mut rest = Vec::new();
            before(end, reader.read_to_end(&mut rest)).await.unwrap();
            assert!(rest == image[GIF.len()..]);
        }
        drop(reader);
        before(end, revalidate(other.get(web, &new_cookie), &other_tag)).await;
        assert!(requested.elapsed() < LEASE);
    };
    let finish = driving(std::slice::from_mut(&mut next), false, finish, |_| end);
    before(end, driving(&mut peers, false, finish, |_| end)).await;
    let close = |tab| before(end, disconnect(tab));
    tokio::join!(
        close(next),
        before(end, join_all(peers.into_iter().map(close)))
    );
    assert!(Instant::now() < end);
}

#[cfg(target_os = "linux")]
async fn stop_bridge(env: &Env, web: &mut Web, stalled: bool) {
    stop_bridge_until(env, web, stalled, None, None).await;
}

#[cfg(target_os = "linux")]
fn stop_deadline(
    started: Instant,
    outer: Option<Instant>,
    quiet_until: Option<Instant>,
) -> Option<Instant> {
    // Reserve the full quiet window before shortening the actual wait.
    let local = started + STEP_TIMEOUT;
    if outer.is_some_and(|end| started >= end) || quiet_until.is_some_and(|quiet| local >= quiet) {
        return None;
    }
    Some(local.min(outer.unwrap_or(local)))
}

#[cfg(target_os = "linux")]
async fn stop_bridge_until(
    env: &Env,
    web: &mut Web,
    stalled: bool,
    outer: Option<Instant>,
    quiet_until: Option<Instant>,
) {
    let pid = web.pid();
    assert!(child_pids(pid).is_empty());
    let record = env.state_dir().join(format!("web/instances/{pid}.json"));
    assert!(record.try_exists().unwrap());
    let started = Instant::now();
    let deadline = stop_deadline(started, outer, quiet_until).expect("missed stop window");
    let now = Instant::now();
    assert!(now < deadline && quiet_until.is_none_or(|quiet| now + STEP_TIMEOUT < quiet));
    assert!(ref_sys::terminate(pid));
    let status = before(deadline, web.wait_exit()).await;
    let elapsed = started.elapsed();
    assert!(elapsed < STEP_TIMEOUT);
    assert_eq!(status.code(), Some(0));
    assert!(process_gone(pid));
    assert!(!record.try_exists().unwrap());
    let connect = tokio::net::TcpStream::connect((LOOPBACK, web.port));
    let probe = before(deadline, connect).await;
    assert_eq!(
        probe.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    // Exactly one child per private root. Do not accept a missing or unreadable
    // stream as empty (Web::stderr defaults to an empty string on read errors).
    let mut logs = std::fs::read_dir(&env.dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("stderr-"));
    let stderr = std::fs::read_to_string(logs.next().unwrap().path()).unwrap();
    assert!(logs.next().is_none() && stderr == web.stderr());
    let http = "ref-web: HTTP drain timed out; closing remaining connections on exit\n";
    let tabs = "ref-web: some tabs did not close in time\n";
    let warnings = stderr.split_inclusive('\n').filter(|s| *s == http).count();
    assert_eq!(warnings, usize::from(stalled));
    assert!(!stderr.split_inclusive('\n').any(|s| s == tabs));
    assert!(stderr == if stalled { http } else { "" });
    eprintln!("exit ms={} http_timeouts={warnings}", elapsed.as_millis());
    assert!(Instant::now() < deadline);
}

#[cfg(target_os = "linux")]
async fn stop_while_stalled(env: &Env, mut web: Web, listener: &TcpListener, image: &[u8]) {
    use tokio::io::AsyncReadExt as _;

    // Both ticks start after this anchor. Reserve the whole stop window
    // before the conservative 27 s boundary; don't drain a stopped socket.
    let opened = Instant::now();
    let quiet_until = opened + Duration::from_secs(27);
    let step = || (Instant::now() + STEP_TIMEOUT).min(quiet_until - STEP_TIMEOUT);
    let open = opened + STEP_TIMEOUT;
    let mut tab = before(open, Tab::open(&web, listener, false)).await;
    let mut worker = before(open, Tab::open(&web, listener, false)).await;
    let bind = step();
    let old = before(bind, tab.link(2, STORED, image, false)).await;
    assert_eq!(old.ttl_ms, 30_000);
    let cookie = before(bind, old.bind(&web)).await;
    let tag = before(step(), first(old.get(&web, &cookie), image)).await;
    let mut reader = before(step(), stalled_get(&web, &old, &cookie, &tag)).await;
    let answer = step();
    before(answer, worker.ask(2, STORED, false)).await;
    before(answer, worker.answer(2, image)).await;
    // Pong fences receipt of the preceding answer, not worker completion.
    let ping = step();
    before(ping, worker.backend.send(Message::Ping(vec![42].into())))
        .await
        .unwrap();
    let pong = before(ping, next_message(&mut worker.backend)).await;
    assert!(matches!(pong, Message::Pong(p) if p[..] == [42]));

    let end = Instant::now() + STEP_TIMEOUT;
    assert!(end < quiet_until);
    let close = async |page: &mut Channel, allow_link: bool| {
        let mut event = before(end, page.next_event()).await;
        if let Event::Text(ref text) = event {
            assert!(allow_link);
            let frame = history_json(text).expect("invalid worker response");
            assert_eq!(frame.as_object().unwrap().len(), 4);
            assert!(frame["kind"] == "response" && frame["id"] == 2 && frame["ok"] == true);
            assert_eq!(frame["result"].as_object().unwrap().len(), 1);
            let image_link = &frame["result"]["image"];
            assert_eq!(image_link.as_object().unwrap().len(), 6);
            let link = Link::deserialize(image_link).unwrap_or_else(|_| panic!("invalid link"));
            for hex in [&link.scope, &link.object, &link.bind] {
                assert_eq!(hex.len(), 64);
                assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
            }
            assert!(link.size == image.len() && link.mime == "image/gif");
            assert_eq!(link.ttl_ms, 30_000);
            event = before(end, page.next_event()).await;
        }
        assert!(
            matches!(event, Event::Close(1001, reason) if reason == "ref-web is shutting down")
        );
        assert!(Instant::now() < end);
    };
    before(end, async {
        tokio::join!(
            stop_bridge_until(env, &mut web, true, Some(end), Some(quiet_until)),
            close(&mut tab.page, false),
            close(&mut worker.page, true)
        );
    })
    .await;

    // Leave the reader paused until after wait_exit. Require actual truncation.
    let mut rest = Vec::new();
    let end = Instant::now() + STEP_TIMEOUT;
    let result = before(end, reader.read_to_end(&mut rest)).await;
    if let Err(e) = result {
        assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset);
    }
    let delivered = GIF.len() + rest.len();
    assert!(delivered < image.len());
    assert!(rest == image[GIF.len()..delivered]);
    eprintln!("HTTP_DRAIN_TIMEOUT delivered={delivered}");
    assert!(Instant::now() < end);
}

#[tokio::test]
async fn slow_get_revocation_replacement_and_shutdown() {
    let _serial = LARGE_CASE.lock().await;
    // Small controls only. In particular, a positive TTL in the old accepted
    // range is not enough, and exactly hitting the completion limit is late.
    let link = json!({
        "scope":"a".repeat(64), "object":"b".repeat(64), "bind":"c".repeat(64),
        "size":GIF.len(), "mime":"image/gif", "ttl_ms":30_000
    });
    let advertised = |v: &Value| Link::deserialize(v).is_ok_and(|l| l.ttl_ms == 30_000);
    assert!(advertised(&link));
    for (key, value) in [
        ("ttl_ms", json!(29_999)),
        ("data", json!(STANDARD.encode(GIF))),
    ] {
        let mut wrong = link.clone();
        wrong[key] = value;
        assert!(!advertised(&wrong));
    }
    let anchor = Instant::now();
    let expires = anchor + Duration::from_secs(30);
    let late = expires + Duration::from_secs(3);
    let check = expires..late;
    assert!(check.contains(&expires) && !check.contains(&late));
    assert!(!check.contains(&(expires - Duration::from_nanos(1))));
    let complete = |at: Instant| at < anchor + STEP_TIMEOUT;
    assert!(complete(anchor) && !complete(anchor + STEP_TIMEOUT));
    #[cfg(target_os = "linux")]
    {
        let local = anchor + STEP_TIMEOUT;
        let earlier = anchor + STEP_TIMEOUT / 2;
        let quiet = local + Duration::from_nanos(1);
        assert!(stop_deadline(anchor, None, None) == Some(local));
        assert!(stop_deadline(anchor, Some(quiet), None) == Some(local));
        assert!(stop_deadline(anchor, Some(earlier), None) == Some(earlier));
        assert!(stop_deadline(anchor, Some(earlier), Some(quiet)) == Some(earlier));
        assert!(stop_deadline(earlier, Some(earlier), None).is_none());
        assert!(stop_deadline(local, Some(earlier), None).is_none());
        assert!(stop_deadline(anchor, Some(earlier), Some(local)).is_none());
    }

    // Compare each upstream session with its own request, not with the other RPC.
    {
        let get = |id: u64, sid: &str, image: &str| json!({"op":"get_image", "id":id, "session_id":sid, "image_id":image});
        let stored = get(2, "session", STORED);
        let new_image = get(3, "session", "new:0:0");
        let other = get(2, "other", STORED);
        let wrong3 = get(3, "other", "new:0:0");
        for (up2, up3, ok2, ok3) in [
            (&stored, &new_image, true, true),
            (&stored, &wrong3, true, false),
            (&other, &new_image, false, true),
            (&other, &wrong3, false, false),
        ] {
            assert_eq!(same_image_session(&stored, up2), ok2);
            assert_eq!(same_image_session(&new_image, up3), ok3);
        }
        assert!(same_image_session(&other, &other));
        assert!(!same_image_session(&other, &stored));
        let upstream = get(5, "session", STORED);
        let mut retry = upstream.clone();
        retry["web_retry"] = true.into();
        assert!(same_image_session(&retry, &upstream));

        let mut bad = new_image.clone();
        for sid in [json!("session "), json!("Session")] {
            bad["session_id"] = sid;
            assert!(!same_image_session(&new_image, &bad));
        }
        assert!(bad.as_object_mut().unwrap().remove("session_id").is_some());
        assert!(!same_image_session(&new_image, &bad));
        assert!(!same_image_session(&bad, &bad));
        for sid in [json!(""), Value::Null, json!(3)] {
            bad["session_id"] = sid;
            assert!(!same_image_session(&new_image, &bad));
            assert!(!same_image_session(&bad, &bad));
        }
    }

    let env = Env::new("images-slow-get");
    let (web, listener) = start(&env, &[]).await;
    let mut image = GIF.to_vec();
    image.resize(16 << 20, 0);
    replace_while_stalled(&web, &listener, &image, true).await;
    replace_while_stalled(&web, &listener, &image, false).await;
    #[cfg(target_os = "linux")]
    stop_while_stalled(&env, web, &listener, &image).await;
}

// One bounded lane only. A supervisor must sample the actual child, its
// birth identity, the process tree and cgroup. These are phase markers,
// not peak measurements, permit counts or authority to scale concurrency.
async fn resource_series(cold: bool) {
    let env = Env::new("images-resources");
    let (web, listener) = start(&env, &[]).await;
    let mut peer = Tab::open(&web, &listener, false).await;
    let anchor = peer.link(2, STORED, GIF, false).await;
    let (size, delays) = if cfg!(debug_assertions) {
        (128 << 10, [50, 300])
    } else {
        (1 << 20, [5_000, 30_000])
    };
    let mut image = GIF.to_vec();
    image.resize(size, 0);
    let rounds = if cold { 1 } else { 4 }; // Warm-up then three equal rounds.
    for round in 0..rounds {
        eprintln!("before cold={cold} round={round} bytes={size}");
        let mut tab = Tab::open(&web, &listener, false).await;
        let cookie = tab.link(2, GOAL, GIF, false).await.bind(&web).await;
        tab.ask(3, STORED, false).await;
        let payload = sized(r#"{"kind":"sample","text":""#, "\"}", size);
        unchanged(&mut tab, payload, false).await;
        tab.answer(3, &image).await;
        let latency = Instant::now();
        small_rpc(&mut peer).await;
        eprintln!("peer round={round} us={}", latency.elapsed().as_micros());
        let link = tab.receive_link(3, size).await;
        let tag = first(link.get(&web, &cookie), &image).await;
        revalidate(link.get(&web, &cookie), &tag).await;
        disconnect(tab).await;
        revoked(&web, &link, &cookie, &tag).await;
        // Only an external denial boundary; not the last worker or HTTP owner.
        let revoked_at = tokio::time::Instant::now();
        eprintln!("revoked round={round}");
        if cold {
            break;
        }
        for ms in delays {
            let target = revoked_at + Duration::from_millis(ms);
            while tokio::time::Instant::now() + STEP_TIMEOUT < target {
                idle_until(&mut peer, tokio::time::Instant::now() + STEP_TIMEOUT).await;
            }
            tokio::time::sleep_until(target).await;
            let sample = tokio::time::Instant::now();
            assert!(sample >= target);
            small_rpc(&mut peer).await;
            eprintln!(
                "idle round={round} target_ms={ms} late_us={} peer_us={}",
                (sample - target).as_micros(),
                sample.elapsed().as_micros()
            );
        }
        let refreshed = peer.link(2, STORED, GIF, false).await;
        assert!(refreshed.scope == anchor.scope && refreshed.object == anchor.object);
    }
    #[cfg(target_os = "linux")]
    {
        let mut web = web;
        stop_bridge(&env, &mut web, false).await;
        assert_eq!(peer.page.next_close().await.0, u16::from(CloseCode::Away));
    }
}

#[tokio::test]
async fn same_process_resource_rounds() {
    let _serial = LARGE_CASE.lock().await;
    resource_series(true).await;
    resource_series(false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shutdown_during_blocked_upstream_write() {
    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpSocket;
    use tokio::time::timeout;

    const WINDOW: u32 = 64 << 10;
    const BODY_LEN: usize = if cfg!(debug_assertions) {
        8 << 20
    } else {
        16 << 20
    };
    const HEADER_LEN: usize = 2 + 8 + 4; // FIN/opcode, length, extended length, mask
    const PREFIX_LEN: usize = 256;

    let _serial = LARGE_CASE.lock().await;
    let env = Env::new("images-blocked-upstream");
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(WINDOW).unwrap();
    socket
        .bind((std::net::Ipv4Addr::LOCALHOST, 0).into())
        .unwrap();
    let listener = socket.listen(2).unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut web = env.start(&["--server", &url]).await;
    let mut peer = Tab::open(&web, &listener, false).await;
    let mut tab = Tab::open(&web, &listener, false).await;
    let link = tab.link(2, STORED, GIF, false).await;
    let cookie = link.bind(&web).await;
    let tag = first(link.get(&web, &cookie), GIF).await;
    let body = sized(
        r#"{"op":"prompt","id":3,"session_id":"session","text":""#,
        "\"}",
        BODY_LEN,
    );
    let wire = tab.page.seal(channel::Kind::Text, body.as_bytes());
    assert!(wire.len() <= 64 << 20);
    timeout(STEP_TIMEOUT, tab.page.ws.send(Message::binary(wire)))
        .await
        .unwrap()
        .unwrap();

    // After hello and get_image, read only the next masked frame's header and prefix.
    let raw = tab.backend.get_mut();
    let interrupt = async {
        let mut header = [0; HEADER_LEN];
        let mut received = vec![0; PREFIX_LEN];
        timeout(STEP_TIMEOUT, async {
            raw.read_exact(&mut header).await.unwrap();
            raw.read_exact(&mut received).await.unwrap();
        })
        .await
        .expect("no upstream frame prefix observed");
        assert_eq!(header[..2], [0x81, 0xff]);
        let len = u64::from_be_bytes(header[2..10].try_into().unwrap());
        assert_eq!(len, BODY_LEN as u64);
        let mask = &header[10..];
        let matches_body = |data: &[u8]| {
            data.iter()
                .enumerate()
                .all(|(i, &b)| b ^ mask[i % mask.len()] == body.as_bytes()[i])
        };
        assert!(matches_body(&received));
        peer.link(2, GOAL, GIF, false).await;
        revalidate(link.get(&web, &cookie), &tag).await;
        let pid = web.pid();
        assert!(child_pids(pid).is_empty());
        assert!(ref_sys::terminate(pid));
        assert!(web.wait_exit().await.success());
        assert!(process_gone(pid));
        let record = env.state_dir().join(format!("web/instances/{pid}.json"));
        assert!(!record.try_exists().unwrap());
        let probe = tokio::net::TcpStream::connect((LOOPBACK, web.port)).await;
        assert_eq!(
            probe.unwrap_err().kind(),
            std::io::ErrorKind::ConnectionRefused
        );
        let warnings = web.stderr();
        assert!(!warnings.contains("HTTP drain timed out"));
        assert!(!warnings.contains("some tabs did not close"));

        // A complete frame in kernel buffers is not evidence of a pending write.
        // Require EOF at a strict prefix, without a replay or interleaved close.
        let mut rest = raw.take(len);
        timeout(STEP_TIMEOUT, rest.read_to_end(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert!(received.len() < BODY_LEN, "no pending write observed");
        assert!(matches_body(&received));
        peer.page.next_close().await
    };
    let (closed, other) = tokio::join!(tab.page.next_close(), interrupt);
    let going_away = u16::from(CloseCode::Away);
    assert_eq!(closed.0, going_away);
    assert_eq!(other.0, going_away);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stalled_image_reader_does_not_block_shutdown() {
    use tokio::io::AsyncReadExt as _;

    let _serial = LARGE_CASE.lock().await;
    let env = Env::new("images-shutdown");
    let (mut web, listener) = start(&env, &[]).await;
    let mut tab = Tab::open(&web, &listener, false).await;
    let mut image = GIF.to_vec();
    image.resize(16 << 20, 0);
    let link = tab.link(2, STORED, &image, false).await;
    let cookie = link.bind(&web).await;
    let mut socket = tokio::net::TcpStream::connect((LOOPBACK, web.port))
        .await
        .unwrap();
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {LOOPBACK}:{}\r\nCookie: {cookie}\r\n\r\n",
        link.path(),
        web.port
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut status = [0; 12];
    tokio::time::timeout(STEP_TIMEOUT, socket.read_exact(&mut status))
        .await
        .unwrap()
        .unwrap();
    assert!(&status == b"HTTP/1.1 200");
    // Hold this socket unread past SIGTERM. Web::drop is not the exit oracle.
    assert!(ref_sys::terminate(web.pid()));
    assert!(web.wait_exit().await.success());
    assert_eq!(tab.page.next_close().await.0, 1001);
    let warnings = web.stderr();
    assert!(warnings.contains("HTTP drain timed out"));
    assert!(!warnings.contains("some tabs did not close"));
    drop(socket);
}

#[tokio::test]
async fn large_history_and_images_share_a_tunnel() {
    let _serial = LARGE_CASE.lock().await;
    let env = Env::new("images-large-history");
    let (web, listener) = start(&env, &[]).await;
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_MESSAGE + 16))
        .max_message_size(Some(MAX_MESSAGE + 16));
    let mut tab = Tab::open_with_config(&web, &listener, false, Some(config)).await;
    // Full-size sealing is a separate release-mode acceptance run. Regular
    // debug builds still cross the slow-path threshold and use real codec caps.
    let [history, range, queue] = if cfg!(debug_assertions) {
        [128 << 10, 256 << 10, 512 << 10]
    } else {
        [20 << 20, (64 << 20) + 1, MAX_MESSAGE]
    };
    tab.request(json!({"id":2,"op":"attach","session_id":"session","foreground":true}))
        .await;
    let info = r#"{"id":"session","live":true,"cwd":"/","agent":"a"}"#;
    let prefix = format!(
        r#"{{"kind":"response","id":2,"ok":true,"result":{{"snapshot":{{"info":{info},"text":""#
    );
    unchanged(&mut tab, sized(&prefix, "\"}}}", history), false).await;

    tab.ask(3, STORED, false).await;
    tab.request(json!({
        "id":4,"op":"messages","session_id":"session","start_seq":0,"end_seq":1
    }))
    .await;
    let prefix = r#"{"kind":"response","id":4,"ok":true,"result":{"messages":[{"text":""#;
    unchanged(&mut tab, sized(prefix, "\"}]}}", range), false).await;
    let prefix = r#"{"kind":"event","session_id":"t","event":{"type":"queue","messages":[{"id":"m","text":""#;
    unchanged(&mut tab, sized(prefix, "\"}]}}", queue), false).await;
    tab.request(json!({"id":5,"op":"undo","session_id":"t"}))
        .await;
    let prefix = r#"{"kind":"response","id":5,"ok":true,"result":{"images":[{"data":""#;
    unchanged(&mut tab, sized(prefix, "\"}]}}", history), true).await;

    let data = STANDARD.encode(GIF);
    let response = format!(
        r#"{{"result":{{"im\u0061ge":{{"mime":"image/gif","data":"{data}"}}}},"ok":true,"kind":"response","id":3}}"#
    );
    let padded = format!("{}{response}", " ".repeat(70 << 10));
    tab.backend
        .send(Message::binary(padded.into_bytes()))
        .await
        .unwrap();
    let link = tab.receive().await;
    assert_eq!(link["id"], 3);
    assert_eq!(link["ok"], true);

    // The envelope limit is independent of the WebSocket message limit.
    let envelope = (64 << 20) + 4096;
    for (id, len) in [(6, envelope), (7, envelope + 1)] {
        tab.ask(id, STORED, false).await;
        let prefix = format!(
            r#"{{"kind":"response","id":{id},"ok":true,"result":{{"image":{{"mime":"image/gif","data":"{data}"}},"pad":""#
        );
        let wire = sized(&prefix, "\"}}", len);
        tab.backend.send(Message::text(wire)).await.unwrap();
        let answer = tab.receive().await;
        assert_eq!(answer["id"], id);
        if len > envelope {
            assert_eq!(answer["code"], "preview_limit");
        } else {
            assert_eq!(answer["ok"], true);
        }
    }
    tab.link(8, GOAL, GIF, false).await;
}

#[tokio::test]
async fn frame_and_fragment_limits() {
    let _serial = LARGE_CASE.lock().await;
    let env = Env::new("images-frames");
    let (web, listener) = start(&env, &[]).await;
    let mut healthy = Tab::open(&web, &listener, false).await;
    for opcode in [0x81, 0x82] {
        let mut tab = Tab::open(&web, &listener, true).await;
        let old = tab.link(2, STORED, GIF, false).await;
        let cookie = old.bind(&web).await;
        let tag = first(old.get(&web, &cookie), GIF).await;
        let mut header = vec![opcode, 127];
        header.extend_from_slice(&(MAX_MESSAGE as u64 + 1).to_be_bytes());
        tab.backend.get_mut().write_all(&header).await.unwrap();
        let close = tokio::time::timeout(std::time::Duration::from_secs(2), tab.page.next_close())
            .await
            .expect("waited for oversized frame body");
        assert_eq!(close, (4413, "upstream limit".into()));
        deny(old.get(&web, &cookie).header("If-None-Match", tag.as_str())).await;
    }

    let mut tab = Tab::open(&web, &listener, false).await;
    // An unmasked text fragment splits a UTF-8 scalar around a Ping.
    tab.backend
        .get_mut()
        .write_all(&[1, 1, 0xe2, 0x89, 0, 0x80, 2, 0x82, 0xac])
        .await
        .unwrap();
    assert!(matches!(tab.page.next_event().await, Event::Text(t) if t == "€"));
    let block = vec![0u8; 8 << 20];
    let raw = tab.backend.get_mut();
    for index in 0..MAX_MESSAGE / block.len() {
        let mut header = vec![if index == 0 { 2 } else { 0 }, 127];
        header.extend_from_slice(&(block.len() as u64).to_be_bytes());
        raw.write_all(&header).await.unwrap();
        raw.write_all(&block).await.unwrap();
    }
    raw.write_all(&[0x80, 1, 0]).await.unwrap();
    assert_eq!(tab.page.next_close().await, (4413, "upstream limit".into()));

    let mut metadata = Tab::open(&web, &listener, false).await;
    metadata
        .send(json!({"kind":"event","session_id":"s".repeat(1025)}))
        .await;
    assert_eq!(metadata.page.next_close().await.0, 4413);
    healthy.link(2, STORED, GIF, false).await;
}

const CLOSE_LIMIT: u16 = 4413;
const CLOSE_BAD_FRAME: u16 = 4400;
const CHUNK: usize = 8 << 20;

async fn small_rpc(tab: &mut Tab) {
    tab.request(json!({"id":90,"op":"ping"})).await;
    let reply = json!({"kind":"response","id":90,"ok":true,"result":{}});
    tab.send(reply.clone()).await;
    assert!(tab.receive().await == reply);
}

// Unmasked server frames, all large enough for the 64-bit length form.
async fn large_header(raw: &mut TestStream, opcode: u8, len: usize) {
    assert!(len > u16::MAX as usize);
    let mut header = [opcode, 127, 0, 0, 0, 0, 0, 0, 0, 0];
    header[2..].copy_from_slice(&(len as u64).to_be_bytes());
    raw.write_all(&header).await.unwrap();
}

async fn exact_snapshot(tab: &mut Tab, binary: bool, len: usize, fragmented: bool) {
    tab.request(json!({"id":2,"op":"attach","session_id":"session","foreground":true}))
        .await;
    let prefix = concat!(
        r#"{"kind":"response","id":2,"ok":true,"result":{"snapshot":{"#,
        r#""info":{"id":"session","live":true,"cwd":"/","agent":"a"},"text":""#,
    );
    let mut text = sized(prefix, "\"}}}", len);
    if !fragmented {
        unchanged(tab, text, binary).await;
        return;
    }
    let opcode = if binary { 2 } else { 1 };
    let chunk = CHUNK.min(len.div_ceil(2));
    text.replace_range(chunk - 1..chunk + 2, "€");
    let raw = tab.backend.get_mut();
    for (i, part) in text.as_bytes().chunks(chunk).enumerate() {
        let last = (i + 1) * chunk >= len;
        let code = if i == 0 { opcode } else { 0 };
        large_header(raw, code | if last { 0x80 } else { 0 }, part.len()).await;
        raw.write_all(part).await.unwrap();
        if i == 0 {
            // Split the scalar around both control frames.
            raw.write_all(&[0x89, 1, 42, 0x8a, 0]).await.unwrap();
        }
    }
    assert!(matches!(next_message(&mut tab.backend).await, Message::Pong(p) if p[..] == [42]));
    match tab.page.next_event().await {
        Event::Text(t) if !binary => assert!(t == text),
        Event::Binary(b) if binary => assert!(b == text.as_bytes()),
        _ => panic!("fragmented snapshot changed kind or did not arrive"),
    }
}

async fn oversized_stream(web: &Web, listener: &TcpListener, opcode: u8, fragmented: bool) {
    let mut tab = Tab::open(web, listener, !fragmented).await;
    let cookie = tab.link(2, GOAL, GIF, false).await.bind(web).await;
    let started = Instant::now();
    let old = tab.link(3, STORED, GIF, false).await;
    let tag = first(old.get(web, &cookie), GIF).await;
    revalidate(old.get(web, &cookie), &tag).await;
    tab.ask(4, STORED, false).await;
    let raw = tab.backend.get_mut();
    if fragmented {
        let block = vec![b'a'; CHUNK];
        for i in 0..MAX_MESSAGE / CHUNK {
            large_header(raw, if i == 0 { opcode } else { 0 }, CHUNK).await;
            raw.write_all(&block).await.unwrap();
        }
        raw.write_all(&[0x80, 1, b'a']).await.unwrap();
    } else {
        large_header(raw, opcode | 0x80, MAX_MESSAGE + 1).await;
    }
    raw.flush().await.unwrap();
    let close = tokio::time::timeout(Duration::from_secs(2), tab.page.next_event())
        .await
        .expect("no immediate rejection");
    assert!(matches!(close, Event::Close(CLOSE_LIMIT, reason) if reason == "upstream limit"));
    revoked(web, &old, &cookie, &tag).await;
    assert!(started.elapsed() < STEP_TIMEOUT);
}

async fn image_error(tab: &mut Tab, code: &str) {
    let reply = tab.receive().await;
    assert_eq!(reply["id"], 3);
    assert_eq!(reply["ok"], false);
    assert_eq!(reply["code"], code);
    assert!(reply["result"].is_null());
    small_rpc(tab).await;
    tab.link(4, GOAL, GIF, false).await;
}

// Grow the file inside a GIF comment extension, not after the trailer.
fn exact_gif(len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(len);
    bytes.extend_from_slice(&GIF[..GIF.len() - 1]);
    bytes.extend_from_slice(&[0x21, 0xfe]);
    let end = len - 2; // Block terminator and GIF trailer.
    while bytes.len() < end {
        let left = end - bytes.len();
        // Each sub-block needs a length byte and 1..=255 data bytes.
        let count = if left == 257 {
            254
        } else {
            (left - 1).min(255)
        };
        assert!(count > 0);
        bytes.push(count as u8);
        bytes.resize(bytes.len() + count, b'x');
    }
    bytes.extend_from_slice(&[0, b';']);
    assert_eq!(bytes.len(), len);
    bytes
}

async fn image_limits(tab: &mut Tab, web: &Web, image: &str, decoded: usize, envelope: usize) {
    let data = STANDARD.encode(GIF);
    let prefix = format!(
        r#"{{"kind":"response","id":3,"ok":true,"result":{{"image":{{"mime":"image/gif","data":"{data}"}},"pad":""#
    );
    for extra in [0, 1] {
        tab.ask(3, image, false).await;
        let wire = sized(&prefix, "\"}}", envelope + extra);
        tab.backend.send(Message::text(wire)).await.unwrap();
        if extra == 1 {
            image_error(tab, "preview_limit").await;
            continue;
        }
        let link = tab.receive_link(3, GIF.len()).await;
        let cookie = link.bind(web).await;
        first(link.get(web, &cookie), GIF).await;
    }

    if cfg!(debug_assertions) {
        return;
    }
    // No JSON padding: both sizes fit in the envelope, including base64 padding.
    let bytes = exact_gif(decoded);
    let link = tab.link(3, image, &bytes, false).await;
    let cookie = link.bind(web).await;
    first(link.get(web, &cookie), &bytes).await;
    drop(bytes);
    let bytes = exact_gif(decoded + 1);
    tab.ask(3, image, false).await;
    let mut wire = String::with_capacity(envelope);
    wire.push_str(concat!(
        r#"{"kind":"response","id":3,"ok":true,"result":{"#,
        r#""image":{"mime":"image/gif","data":""#,
    ));
    STANDARD.encode_string(&bytes, &mut wire);
    wire.push_str("\"}}}");
    assert!(wire.len() <= envelope);
    tab.backend.send(Message::text(wire)).await.unwrap();
    image_error(tab, "preview_limit").await;
}

#[tokio::test]
async fn exact_envelopes_and_fragment_success() {
    let _serial = LARGE_CASE.lock().await;
    let env = Env::new("images-exact");
    let (web, listener) = start(&env, &[]).await;
    let mut tab = Tab::open_with_config(&web, &listener, false, Some(wide_window())).await;
    const SLOW: usize = 64 << 10;
    let max = if cfg!(debug_assertions) {
        4 * SLOW
    } else {
        MAX_MESSAGE
    };
    for binary in [false, true] {
        for len in [SLOW - 1, SLOW, SLOW + 1, max - 1, max] {
            exact_snapshot(&mut tab, binary, len, false).await;
            small_rpc(&mut tab).await;
        }
        for len in [max - 1, max] {
            exact_snapshot(&mut tab, binary, len, true).await;
            small_rpc(&mut tab).await;
        }
    }
    image_limits(&mut tab, &web, STORED, 48 << 20, 67_112_960).await;
    const MD_ENVELOPE: usize = 27_966_124;
    image_limits(&mut tab, &web, &markdown(), 20 << 20, MD_ENVELOPE).await;

    // Even an oversized late answer must respect the prior revocation.
    tab.ask(3, &markdown(), false).await;
    tab.send(json!({"kind":"config_changed","warnings":[]}))
        .await;
    assert_eq!(tab.receive().await["kind"], "config_changed");
    let data = STANDARD.encode(GIF);
    let prefix = format!(
        r#"{{"kind":"response","ok":true,"result":{{"image":{{"mime":"image/gif","data":"{data}"}},"pad":""#
    );
    let late = sized(&prefix, r#""},"id":3}"#, MD_ENVELOPE + 1);
    tab.backend.send(Message::text(late)).await.unwrap();
    image_error(&mut tab, "preview_unbound").await;

    let escaped = data.replacen('R', r"\u0052", 1);
    let wire = format!(
        r#"{{"result":{{"im\u0061ge":{{"mime":"image/gif","data":"{escaped}"}}}},"ok":true,"kind":"response","id":3}}"#
    );
    tab.ask(3, STORED, false).await;
    tab.backend
        .send(Message::binary(wire.into_bytes()))
        .await
        .unwrap();
    let escaped_link = tab.receive_link(3, GIF.len()).await;
    let bound = escaped_link.bind(&web).await;
    first(escaped_link.get(&web, &bound), GIF).await;
    // A canonical prefix must not bypass full validation in the worker.
    tab.ask(3, STORED, false).await;
    let duplicate = format!(
        r#"{{"kind":"response","id":3,"ok":true,"result":{{"image":{{"mime":"image/gif","data":"{data}"}}}},"id":3}}"#
    );
    tab.backend.send(Message::text(duplicate)).await.unwrap();
    image_error(&mut tab, "preview_invalid_image").await;
    for (mime, encoded) in [("image/png", data.as_str()), ("image/gif", "!!!!")] {
        tab.ask(3, STORED, false).await;
        tab.send(json!({
            "kind":"response","id":3,"ok":true,"result":{"image":{"mime":mime,"data":encoded}}
        }))
        .await;
        image_error(&mut tab, "preview_invalid_image").await;
    }
    unchanged(&mut tab, "[1,2]".into(), false).await;
    for bad in [
        r#"{"id":3,"\u0069d":4,"kind":"response","result":{"image":{}}}"#,
        "\u{feff}{\"kind\":\"response\",\"id\":3,\"result\":{\"image\":{}}}",
        r#"{"kind":"response","result":[{}],"ok":true,"id":3}"#,
        r#"{"kind":"response","id":99,"ok":true,"result":{"image":{"data":"private"}}}"#,
    ] {
        let mut broken = Tab::open(&web, &listener, false).await;
        broken.ask(3, STORED, false).await;
        broken.backend.send(Message::text(bad)).await.unwrap();
        assert!(matches!(
            broken.page.next_event().await,
            Event::Close(CLOSE_BAD_FRAME, _)
        ));
        small_rpc(&mut tab).await;
    }
    for opcode in [1, 2] {
        for fragmented in [false, true] {
            oversized_stream(&web, &listener, opcode, fragmented).await;
            tab.link(3, STORED, GIF, false).await;
            let mut replacement = Tab::open(&web, &listener, false).await;
            small_rpc(&mut replacement).await;
        }
    }
}

#[tokio::test]
async fn roundtrip_and_revalidate() {
    let env = Env::new("images-roundtrip");
    let (web, listener) = start(&env, &[]).await;
    let mut tab = Tab::open(&web, &listener, false).await;
    let mut cookie = None;
    let mut objects = Vec::new();
    let mut id = 2;
    for image in [STORED, GOAL, &markdown()] {
        let link = tab.link(id, image, GIF, false).await;
        assert!(!objects.contains(&link.object));
        objects.push(link.object.clone());
        let bound = link.bind(&web).await;
        assert!(cookie.get_or_insert(bound.clone()).as_str() == bound.as_str());
        deny(link.post(&web)).await;
        let tag = first(link.get(&web, &bound), GIF).await;
        revalidate(link.get(&web, &bound), &tag).await;
        let same = tab.link(id + 1, image, GIF, false).await;
        assert!(same.path() == link.path());
        assert!(same.bind != link.bind);
        revalidate(same.get(&web, &bound), &tag).await;
        id += 2;
    }
    let cookie = cookie.unwrap();
    let original = tab.link(id, &markdown(), GIF, false).await;
    let tag = first(original.get(&web, &cookie), GIF).await;
    let changed = queued_gif();
    assert!(changed.len() == GIF.len() && changed != GIF);
    let new = tab.link(id + 1, &markdown(), &changed, false).await;
    assert!(original.path() != new.path());
    deny(
        original
            .get(&web, &cookie)
            .header("If-None-Match", tag.as_str()),
    )
    .await;
    let req = new.get(&web, &cookie).header("If-None-Match", tag.as_str());
    assert!(first(req, &changed).await != tag);
    let retry = tab.link(id + 2, &markdown(), &changed, true).await;
    assert!(retry.path() != new.path());
    deny(new.get(&web, &cookie)).await;
    assert!(retry.bind(&web).await == cookie);
    deny(new.post(&web)).await;

    // Same slot spelling, different chats. Both approvals must reach the upstream.
    // Explicit conditional GETs exercise the bridge, not a browser cache hit.
    let start = Instant::now();
    let left = tab.resource(20, "left", GIF, false).await;
    assert!(
        !objects.contains(&left.object),
        "resource aliased an unmarked image"
    );
    assert!(left.bind(&web).await == cookie);
    let tag = resource_get(left.get(&web, &cookie), GIF, None).await;
    let right = tab.resource(21, "right", GIF, false).await;
    assert!(right.path() == left.path() && right.bind != left.bind);
    let anonymous = web.http.get(web.url(&right.path()));
    deny(anonymous.header("If-None-Match", tag.as_str())).await;
    resource_get(right.get(&web, &cookie), GIF, Some(&tag)).await;

    // Replace only the right source. Equal length and MIME cannot stand in for bytes.
    let different = tab.resource(22, "right", &changed, false).await;
    assert!(different.scope == left.scope && different.object != left.object);
    deny(right.post(&web)).await;
    let req = different
        .get(&web, &cookie)
        .header("If-None-Match", tag.as_str());
    let changed_tag = resource_get(req, &changed, None).await;
    assert!(changed_tag != tag, "different resource reused validator");
    resource_get(left.get(&web, &cookie), GIF, Some(&tag)).await;

    let right = tab.resource(23, "right", GIF, false).await;
    assert!(right.path() == left.path());
    revoked(&web, &different, &cookie, &changed_tag).await;
    let unused = tab.resource(24, "left", GIF, false).await;
    assert!(unused.path() == right.path() && unused.bind != right.bind);
    tab.remove_stored("left").await;
    deny(unused.post(&web)).await;
    assert!(resource_get(right.get(&web, &cookie), GIF, None).await == tag);
    resource_get(right.get(&web, &cookie), GIF, Some(&tag)).await;
    tab.remove_stored("right").await;
    revoked(&web, &right, &cookie, &tag).await;
    deny(
        right
            .get(&web, &cookie)
            .header("If-None-Match", format!("W/{tag}")),
    )
    .await;

    let retry_start = Instant::now();
    let again = tab.resource(25, "left", GIF, false).await;
    assert!(again.path() == left.path() && again.bind != unused.bind);
    deny(unused.post(&web)).await;
    resource_get(again.get(&web, &cookie), GIF, Some(&tag)).await;
    let other = tab.resource(26, "right", GIF, false).await;
    assert!(other.path() == again.path());
    deny(right.post(&web)).await;
    assert!(start.elapsed() < STEP_TIMEOUT); // Neither codes nor leases expired.

    // Retry bypasses the cache only for the requesting slot and this attempt.
    let retry = tab.resource(27, "left", GIF, true).await;
    assert!(retry.scope == again.scope && retry.object != again.object);
    deny(again.post(&web)).await;
    assert!(retry.bind(&web).await == cookie);
    let retry_tag = first(retry.get(&web, &cookie), GIF).await;
    assert!(retry_tag != tag);
    revalidate(retry.get(&web, &cookie), &retry_tag).await;
    assert!(other.bind(&web).await == cookie);
    resource_get(other.get(&web, &cookie), GIF, Some(&tag)).await;
    tab.remove_stored("right").await;
    revoked(&web, &other, &cookie, &tag).await;
    revalidate(retry.get(&web, &cookie), &retry_tag).await;
    let bypass = tab.resource(28, "left", GIF, true).await;
    assert!(bypass.scope == left.scope);
    assert!(bypass.object != retry.object && bypass.object != left.object);
    revoked(&web, &retry, &cookie, &retry_tag).await;
    let bypass_tag = first(bypass.get(&web, &cookie), GIF).await;
    assert!(bypass_tag != retry_tag && bypass_tag != tag);
    let normal = tab.resource(29, "left", GIF, false).await;
    assert!(normal.path() == left.path());
    revoked(&web, &bypass, &cookie, &bypass_tag).await;
    resource_get(normal.get(&web, &cookie), GIF, Some(&tag)).await;
    assert!(retry_start.elapsed() < STEP_TIMEOUT);

    let mut peer = Tab::open(&web, &listener, false).await;
    let remote = peer.resource(2, "left", GIF, false).await;
    assert!(remote.scope != normal.scope && remote.object != normal.object);
    let peer_cookie = remote.bind(&web).await;
    let remote_tag = resource_get(remote.get(&web, &peer_cookie), GIF, None).await;
    assert!(remote_tag != tag);
    deny(
        remote
            .get(&web, &cookie)
            .header("If-None-Match", remote_tag.as_str()),
    )
    .await;
    let wrong = peer_cookie.replace(&remote.scope, &normal.scope);
    deny(
        normal
            .get(&web, &wrong)
            .header("If-None-Match", tag.as_str()),
    )
    .await;
    resource_get(normal.get(&web, &cookie), GIF, Some(&tag)).await;
}

#[tokio::test]
async fn isolation_and_expiry() {
    // Wall-clock expiry boundaries are exercised with synthetic Instants in image_get.rs.
    let env = Env::new("images-isolation");
    let (web, listener) = start(&env, &[]).await;
    let other = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let mut a = Tab::open(&web, &listener, false).await;
    let mut b = Tab::open(&web, &other, true).await;
    let one = a.link(2, STORED, GIF, false).await;
    let two = b.link(2, STORED, GIF, false).await;
    assert_ne!(one.scope, two.scope);
    assert_ne!(one.object, two.object);
    deny(
        web.http
            .post(one.binding(&web))
            .header("Origin", web.origin())
            .json(&json!({"bind":two.bind})),
    )
    .await;
    let ca = one.bind(&web).await;
    let cb = two.bind(&web).await;
    let tag = first(one.get(&web, &ca), GIF).await;
    let url = web.url(&one.path());
    deny(web.http.get(&url).header("If-None-Match", tag.as_str())).await;
    // Another scope's cookie alongside the target scope cookie is ignored, not rejected.
    revalidate(one.get(&web, &format!("{ca}; {cb}")), &tag).await;
    for invalid in [
        &cb,
        &format!("{ca}; {ca}"),
        &cb.replace(&two.scope, &one.scope),
    ] {
        deny(one.get(&web, invalid).header("If-None-Match", tag.as_str())).await;
    }
    deny(two.get(&web, &ca).header("If-None-Match", "*")).await;
    let unused = a.link(3, GOAL, GIF, false).await;
    drop(a);
    tokio::time::timeout(STEP_TIMEOUT, async {
        loop {
            let response = one.get(&web, &ca).send().await.unwrap();
            if response.status() == 404 {
                break;
            }
            tokio::time::sleep(POLL_FAST).await;
        }
    })
    .await
    .unwrap();
    deny(one.get(&web, &ca).header("If-None-Match", tag.as_str())).await;
    deny(unused.post(&web)).await;
    first(two.get(&web, &cb), GIF).await;
}

#[tokio::test]
async fn invalidations_and_late_frames() {
    let env = Env::new("images-revoke");
    let (web, listener) = start(&env, &[]).await;
    let mut tab = Tab::open(&web, &listener, false).await;
    let link = tab.link(2, &markdown(), GIF, false).await;
    let cookie = link.bind(&web).await;
    let tag = first(link.get(&web, &cookie), GIF).await;
    tab.ask(3, &markdown(), false).await;
    tab.send(json!({"kind":"config_changed","warnings":[]}))
        .await;
    assert_eq!(tab.receive().await["kind"], "config_changed");
    deny(
        link.get(&web, &cookie)
            .header("If-None-Match", tag.as_str()),
    )
    .await;
    tab.answer(3, GIF).await;
    let late = tab.receive().await;
    assert_eq!(late["id"], 3);
    assert_eq!(late["code"], "preview_unbound");
    assert!(late["result"]["image"].is_null());
    tab.ask(4, &markdown(), false).await;
    tab.reject(4, "preview_permission", "preview_permission")
        .await;
    let replaced = tab.link(5, &markdown(), GIF, false).await;
    assert_ne!(replaced.path(), link.path());
    let tag = first(replaced.get(&web, &cookie), GIF).await;
    tab.send(json!({
        "kind":"event", "session_id":"session",
        "event":{"type":"removed","message_id":"message"}
    }))
    .await;
    assert_eq!(tab.receive().await["event"]["type"], "removed");
    deny(
        replaced
            .get(&web, &cookie)
            .header("If-None-Match", tag.as_str()),
    )
    .await;
    deny(replaced.post(&web)).await;
    tab.ask(6, STORED, false).await;
    tab.answer(6, b"<svg/>").await;
    assert_eq!(tab.receive().await["code"], "preview_invalid_image");
}

async fn revoked(web: &Web, link: &Link, cookie: &str, tag: &str) {
    deny(link.get(web, cookie)).await;
    for condition in [tag, "*"] {
        deny(link.get(web, cookie).header("If-None-Match", condition)).await;
    }
    deny(link.post(web)).await;
}

async fn other_session(tab: &mut Tab) -> Link {
    tab.request(json!({
        "op":"get_image", "id":2, "session_id":"other", "image_id":STORED
    }))
    .await;
    tab.answer(2, GIF).await;
    let frame = tab.receive().await;
    assert_eq!(frame["id"], 2);
    serde_json::from_value(frame["result"]["image"].clone()).unwrap()
}

#[tokio::test]
async fn resubscribe_retires_stale_queue_grants() {
    let env = Env::new("images-resubscribe");
    let (web, listener) = start(&env, &[]).await;
    let mut tab = Tab::open(&web, &listener, false).await;
    let mut peer = Tab::open(&web, &listener, false).await;
    let remote = peer.link(2, STORED, GIF, false).await;
    let peer_cookie = remote.bind(&web).await;
    let info = |id: &str| json!({"id":id,"agent":"a","cwd":"/","live":true});
    let sessions = json!([info("session"), info("other")]);
    let watch = |id: u64, enabled: bool| json!({"id":id,"op":"watch_all","enabled":enabled});
    let ack = |id: u64| {
        json!({
            "kind":"response", "id":id, "ok":true, "result":{"sessions":sessions}
        })
    };
    let empty = json!({
        "kind":"event", "session_id":"session", "event":{"type":"queue", "messages":[]}
    });
    tab.request(watch(3, true)).await;
    tab.send(ack(3)).await;
    assert_eq!(tab.receive().await["id"], 3);
    tab.send(empty.clone()).await;
    assert_eq!(tab.receive().await, empty);
    let initial = tab.link(4, STORED, GIF, false).await;
    let cookie = initial.bind(&web).await;
    tab.request(watch(5, false)).await;
    deny(initial.get(&web, &cookie)).await;
    tab.request(watch(6, true)).await;
    tab.request(watch(7, true)).await;
    for frame in [ack(5), ack(6), empty.clone(), ack(7)] {
        tab.send(frame.clone()).await;
        assert_eq!(tab.receive().await, frame);
    }

    let other = other_session(&mut tab).await;
    let start = std::time::Instant::now();
    let old = tab.link(8, STORED, GIF, false).await;
    let tag = first(old.get(&web, &cookie), GIF).await;
    revalidate(old.get(&web, &cookie), &tag).await;
    tab.ask(9, STORED, false).await;
    tab.send(empty.clone()).await;
    assert_eq!(tab.receive().await, empty);
    revoked(&web, &old, &cookie, &tag).await;
    assert!(start.elapsed() < STEP_TIMEOUT);
    let fresh = tab.link(10, STORED, GIF, false).await;
    assert!(old.object != fresh.object);
    tab.answer(9, GIF).await;
    let late = tab.receive().await;
    assert_eq!(late["id"], 9);
    assert_eq!(late["code"], "preview_unbound");
    tab.send(empty.clone()).await;
    assert_eq!(tab.receive().await, empty);
    first(fresh.get(&web, &cookie), GIF).await;
    first(other.get(&web, &cookie), GIF).await;
    first(remote.get(&web, &peer_cookie), GIF).await;

    // Lose the only subscription. Regrant the neighbor *after* watch-off,
    // which independently retires every unattached session's grants.
    tab.request(watch(11, false)).await;
    tab.send(ack(11)).await;
    assert_eq!(tab.receive().await, ack(11));
    let other = other_session(&mut tab).await;
    let start = Instant::now();
    let old = tab.link(12, STORED, GIF, false).await;
    let tag = first(old.get(&web, &cookie), GIF).await;
    revalidate(old.get(&web, &cookie), &tag).await;
    let history = "history:0:0";
    let past = tab.link(13, history, GIF, false).await;
    let past_tag = first(past.get(&web, &cookie), GIF).await;
    tab.ask(14, STORED, false).await;
    let attach = json!({"id":15,"op":"attach","session_id":"session","foreground":true});
    let reply = json!({
        "kind":"response", "id":15, "ok":true,
        "result":{"snapshot":{"info":info("session"), "queued":[]}}
    });
    tab.request(attach.clone()).await;
    tab.send(reply.clone()).await;
    assert_eq!(tab.receive().await, reply);
    revoked(&web, &old, &cookie, &tag).await;
    revoked(&web, &past, &cookie, &past_tag).await;
    assert!(start.elapsed() < STEP_TIMEOUT);
    tab.answer(14, GIF).await;
    let late = tab.receive().await;
    assert_eq!(late["id"], 14);
    assert_eq!(late["ok"], false);
    assert_eq!(late["code"], "preview_unbound");
    assert!(late["result"].is_null());
    first(other.get(&web, &cookie), GIF).await;
    first(remote.get(&web, &peer_cookie), GIF).await;

    // History is still eligible. Its fresh grant must survive both a known
    // snapshot and a subsequent queue that doesn't mention the history mid.
    let fresh = tab.link(16, history, GIF, false).await;
    assert!(fresh.object != past.object);
    let fresh_tag = first(fresh.get(&web, &cookie), GIF).await;
    assert!(fresh_tag != past_tag);
    tab.request(attach).await;
    tab.send(reply.clone()).await;
    assert_eq!(tab.receive().await, reply);
    tab.send(empty.clone()).await;
    assert_eq!(tab.receive().await, empty);
    assert!(fresh.bind(&web).await == cookie);
    revalidate(fresh.get(&web, &cookie), &fresh_tag).await;
    let again = tab.link(17, history, GIF, false).await;
    assert!(again.object == fresh.object && again.bind != fresh.bind);
    revalidate(again.get(&web, &cookie), &fresh_tag).await;
}

async fn real_rpc(page: &mut Channel, request: Value) -> Value {
    observed_rpc(page, request, None).await
}

fn same_projection(info: &Value, expected: &Value) {
    for field in ["id", "agent", "cwd", "live"] {
        assert!(
            info[field] == expected[field],
            "changed session projection: {field}"
        );
    }
}

// No competing invalidation may explain the old links disappearing at attach.
fn check_gap_frame(frame: &Value, expected: &Value) {
    let sid = &expected["id"];
    match frame["kind"].as_str() {
        Some("event") if frame["session_id"] == *sid => {
            assert_eq!(frame["event"]["type"], "info");
            same_projection(&frame["event"]["info"], expected);
        }
        Some("sessions") => {
            let list = frame["sessions"].as_array().unwrap();
            let info = list.iter().find(|s| s["id"] == *sid).unwrap();
            same_projection(info, expected);
        }
        Some("history_changed") => {
            let change = &frame["change"];
            assert!(!(change["kind"] == "deleted" && change["session_id"] == *sid));
            if change["session"]["id"] == *sid {
                same_projection(&change["session"], expected);
            }
        }
        Some("config_changed" | "response") => panic!("unexpected frame during observation gap"),
        _ => {}
    }
}

async fn observed_rpc(page: &mut Channel, request: Value, gap_info: Option<&Value>) -> Value {
    let data = serde_json::to_vec(&request).unwrap();
    let wire = page.seal(channel::Kind::Text, &data);
    page.ws.send(Message::binary(wire)).await.unwrap();
    loop {
        let frame: Value = serde_json::from_str(&page.next_text().await).unwrap();
        if frame["kind"] == "response" && frame["id"] == request["id"] {
            assert_eq!(frame["ok"], true);
            if request["op"] == "get_image" {
                assert_eq!(frame["result"].as_object().unwrap().len(), 1);
            }
            if let Some(info) = gap_info
                && frame["result"]["session"]["id"] == info["id"]
            {
                same_projection(&frame["result"]["session"], info);
            }
            return frame["result"].clone();
        }
        if let Some(info) = gap_info {
            check_gap_frame(&frame, info);
        }
    }
}

// Hold a real run without starting a model or generating a title.
struct Busy {
    session: Arc<Session>,
    title_started: bool,
    id: u64,
    release: Option<tokio::sync::oneshot::Sender<()>>,
    shutdown: tokio_util::sync::CancellationToken,
    finished: bool,
}

impl Busy {
    fn start(hub: &Arc<Hub>, session: &Arc<Session>) -> Self {
        let title_started = {
            let mut state = session.lock();
            assert!(state.info.status == ref_proto::SessionStatus::Idle);
            assert!(
                state.info.busy_since.is_none() && state.run.is_none() && state.queue.is_empty()
            );
            std::mem::replace(&mut state.title_started, true)
        };
        let (release, gate) = tokio::sync::oneshot::channel();
        let started = ref_server::engine::start_custom_run(hub, session, |_, _, _| async move {
            let _ = gate.await;
        });
        if started.is_err() {
            session.lock().title_started = title_started;
            panic!("busy start failed");
        }
        let installed = session.lock().run.as_ref().map(|run| run.id);
        let Some(id) = installed else {
            hub.shutdown.cancel();
            session.lock().title_started = title_started;
            panic!("busy run not installed");
        };
        Self {
            session: session.clone(),
            title_started,
            id,
            release: Some(release),
            shutdown: hub.shutdown.clone(),
            finished: false,
        }
    }

    fn info(&self, idle: &Value) -> Value {
        let current = self.session.info();
        let mut expected = idle.clone();
        expected["status"] = json!(ref_proto::SessionStatus::Busy);
        expected["busy_since"] = current.busy_since.expect("busy start time").into();
        assert!(json!(current) == expected, "unexpected busy info");
        expected
    }

    async fn finish(mut self, end: Instant) {
        {
            let state = self.session.lock();
            let run = state.run.as_ref().expect("busy run missing");
            assert!(
                run.id == self.id && !run.cancel.is_cancelled(),
                "busy run changed"
            );
            assert!(state.queue.is_empty() && !self.shutdown.is_cancelled());
            assert!(Instant::now() < end, "busy release late");
            self.release
                .take()
                .unwrap()
                .send(())
                .expect("busy gate closed");
        }
        // Releasing the gate isn't a join. Wait for finish_run under the session lock.
        let idle = wait_until("busy finish", || {
            let state = self.session.lock();
            if let Some(run) = &state.run {
                assert!(
                    run.id == self.id && !run.cancel.is_cancelled(),
                    "busy run changed"
                );
            }
            state.run.is_none()
        });
        before(end, idle).await;
        {
            let state = self.session.lock();
            assert!(state.run.is_none() && state.queue.is_empty());
            assert!(state.info.status == ref_proto::SessionStatus::Idle);
            assert!(state.info.busy_since.is_none());
        }
        self.finished = true;
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        if !self.finished {
            self.shutdown.cancel();
            drop(self.release.take());
        }
        self.session.lock().title_started = self.title_started;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryPath {
    Direct,
    Bridge,
    HeldReply,
}

// Only the third path has this extra hop. Hold the Hub's original response,
// not a reconstruction. This proves pending RPC overlap, not a running worker.
async fn relay_history(
    listener: TcpListener,
    target: std::net::SocketAddr,
    token: &'static str,
    rpc_id: u64,
    held: tokio::sync::oneshot::Sender<()>,
    mut release: tokio::sync::oneshot::Receiver<()>,
) {
    use tokio_tungstenite::tungstenite::handshake::server::Request;

    assert_eq!(rpc_id, 8);
    assert!(target.ip().is_loopback());
    let end = Instant::now() + STEP_TIMEOUT;
    let connect = async {
        let (socket, peer) = listener.accept().await.unwrap();
        assert!(peer.ip().is_loopback());
        #[allow(clippy::result_large_err)]
        let check = |req: &Request, response| {
            assert!(req.uri().path() == "/");
            assert!(req.uri().query() == Some(format!("token={token}").as_str()));
            Ok(response)
        };
        let web = tokio_tungstenite::accept_hdr_async_with_config(
            TestStream::Plain(socket),
            check,
            Some(wide_window()),
        )
        .await
        .unwrap();
        let stream = tokio::net::TcpStream::connect(target).await.unwrap();
        let (hub, _) = tokio_tungstenite::client_async_with_config(
            format!("ws://{target}/?token={token}"),
            TestStream::Plain(stream),
            Some(wide_window()),
        )
        .await
        .unwrap();
        (web, hub)
    };
    let (mut web, mut hub) = before(end, connect).await;
    let forward = async {
        let mut held = Some(held);
        let mut saved = None;
        let mut released = false;
        let mut hold_until = None;
        let mut sid: Option<String> = None;
        let mut image_key: Option<String> = None;
        // IDs are unique even for repeated snapshots and ranges.
        let mut expected = [
            (1, "hello"),
            (2, "create_session"),
            (3, "list_sessions"),
            (4, "attach"),
            (16, "messages"),
            (6, "close"),
            (7, "list_history"),
            (15, "attach"),
            (17, "messages"),
            (12, "prompt"),
            (8, "get_image"),
            (9, "prompt"),
            (5, "messages"),
            (18, "attach"),
            (10, "remove_queued"),
            (13, "remove_queued"),
            (11, "undo"),
            (14, "ping"),
        ]
        .into_iter();
        let mut pending = std::collections::VecDeque::new();
        let mut finished = false;
        let mut undo_info = None;
        let mut tail_seen = false;
        loop {
            let step = Instant::now() + STEP_TIMEOUT;
            let until = step.min(hold_until.unwrap_or(step));
            let closed = before(until, async {
                tokio::select! {
                    result = &mut release, if !released => {
                        result.unwrap();
                        web.send(saved.take().unwrap()).await.unwrap();
                        released = true;
                        hold_until = None;
                    }
                    msg = web.next() => match msg.unwrap().unwrap() {
                        Message::Text(text) => {
                            let req = history_json(&text).expect("invalid history request");
                            let (id, op) = expected.next().unwrap();
                            assert!(req["id"].as_u64() == Some(id) && req["op"] == op);
                            if id == 1 {
                                assert!(req["version"] == 8 && req["client"] == "ref-web-test");
                                assert!(req["token"].is_null());
                            }
                            if id == rpc_id {
                                assert!(held.is_some() && pending.is_empty());
                                assert!(req["image_id"] == image_key.as_deref().unwrap());
                            }
                            if !matches!(id, 1..=3 | 7 | 14) {
                                assert!(req["session_id"] == sid.as_deref().unwrap());
                            }
                            if id == 9 || id == 5 {
                                assert!(saved.is_some());
                            }
                            pending.push_back(id);
                            drop(req);
                            hub.send(Message::Text(text)).await.unwrap();
                        }
                        Message::Ping(_) | Message::Pong(_) => web.flush().await.unwrap(),
                        Message::Close(None) => {
                            assert!(expected.next().is_none());
                            assert!(finished && released && saved.is_none() && pending.is_empty());
                            hub.close(None).await.unwrap();
                            return true;
                        }
                        _ => panic!("unexpected Web frame"),
                    },
                    msg = hub.next() => match msg.unwrap().unwrap() {
                        Message::Text(text) => {
                            let frame = history_json(&text).expect("invalid Hub frame");
                            if finished {
                                // The page may already be stopping. Check the last broadcast
                                // here too, against the Info queued synchronously by Undo.
                                assert!(!tail_seen);
                                let last = undo_info.as_ref().unwrap();
                                assert!(valid_sessions(&frame, sid.as_deref(), Some(last)));
                                tail_seen = true;
                            } else if pending.front() == Some(&11) && frame["event"]["type"] == "info" {
                                assert!(undo_info.replace(frame["event"]["info"].clone()).is_none());
                            }
                            let response = frame["kind"] == "response";
                            if response {
                                let id = frame["id"].as_u64().unwrap();
                                assert_eq!(pending.pop_front(), Some(id));
                                assert!(frame["ok"] == true);
                                let result = &frame["result"];
                                match id {
                                    1 => assert!(result["protocol"] == 8),
                                    2 => {
                                        let id = result["session"]["id"].as_str().unwrap();
                                        sid = Some(id.to_owned());
                                    }
                                    4 | 15 | 18 => {
                                        let snapshot = &result["snapshot"];
                                        assert!(snapshot["info"]["id"] == sid.as_deref().unwrap());
                                        let mid = snapshot["messages"][0]["id"].as_str().unwrap();
                                        image_key = Some(ref_proto::image_id(mid, 1, 0));
                                    }
                                    14 => finished = true,
                                    _ => {}
                                }
                            }
                            if response && frame["id"] == rpc_id {
                                let expected = ref_proto::ImageData::new(
                                    "image/gif", STANDARD.encode(GIF),
                                );
                                assert_eq!(frame.as_object().unwrap().len(), 5);
                                assert!(frame.get("error") == Some(&Value::Null));
                                assert!(frame["result"] == json!({"image":expected}));
                                assert!(saved.replace(Message::Text(text)).is_none());
                                hold_until = Some(Instant::now() + STEP_TIMEOUT);
                                held.take().unwrap().send(()).unwrap();
                            } else {
                                drop(frame);
                                web.send(Message::Text(text)).await.unwrap();
                            }
                        }
                        Message::Ping(_) | Message::Pong(_) => hub.flush().await.unwrap(),
                        _ => panic!("unexpected Hub frame or early close"),
                    },
                }
                false
            })
            .await;
            if closed {
                return;
            }
        }
    };
    tokio::select! {
        biased;
        _ = listener.accept() => panic!("second history connection"),
        () = forward => {}
    }
}

enum HistorySocket {
    Direct(Box<Ws>),
    Bridge(Box<Channel>),
}

fn queued_gif() -> Vec<u8> {
    let mut bytes = GIF.to_vec();
    bytes[13] = 127; // Only change the first global colour table entry.
    bytes
}

// Don't let a later key erase evidence of a leak (even inside an array).
// The fixture has no floating-point fields. Build just one tree per frame.
fn history_json(text: &str) -> Option<Value> {
    use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

    #[derive(Clone, Copy)]
    struct Wire;

    impl<'de> DeserializeSeed<'de> for Wire {
        type Value = Value;

        fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
            d.deserialize_any(self)
        }
    }

    impl<'de> Visitor<'de> for Wire {
        type Value = Value;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("history JSON")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
            let mut fields = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if fields.contains_key(&key) {
                    return Err(de::Error::custom("duplicate key"));
                }
                fields.insert(key, map.next_value_seed(Wire)?);
            }
            Ok(Value::Object(fields))
        }

        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Value, S::Error> {
            let mut items = Vec::new();
            while let Some(item) = seq.next_element_seed(Wire)? {
                items.push(item);
            }
            Ok(Value::Array(items))
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
            Ok(v.into())
        }

        fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
            Ok(v.into())
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
            Ok(v.into())
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
            Ok(v.into())
        }

        fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }
    }

    let mut parser = serde_json::Deserializer::from_str(text);
    let root = Wire.deserialize(&mut parser).ok()?;
    parser.end().ok()?;
    root.is_object().then_some(root)
}

fn clean_meta(v: &Value) -> bool {
    fn clean(v: &Value, images: &[String; 2]) -> bool {
        let clear = |s: &str| images.iter().all(|data| !s.contains(data.as_str()));
        match v {
            Value::Object(fields) => fields.iter().all(|(key, value)| {
                !matches!(key.as_str(), "data" | "image" | "images")
                    && clear(key)
                    && clean(value, images)
            }),
            Value::Array(items) => items.iter().all(|item| clean(item, images)),
            Value::String(s) => clear(s),
            _ => true,
        }
    }
    clean(v, &[STANDARD.encode(GIF), STANDARD.encode(queued_gif())])
}

fn valid_info(info: &Value, sid: &str) -> bool {
    let Ok(parsed) = ref_proto::SessionInfo::deserialize(info) else {
        return false;
    };
    !sid.is_empty()
        && parsed.id == sid
        && parsed.status == ref_proto::SessionStatus::Idle
        && parsed.attached <= 1
        && (parsed.live || parsed.attached == 0)
        && parsed.goal.is_none()
        && parsed.todos.is_empty()
        && parsed.last_error.is_none()
        && parsed.busy_since.is_none()
        && parsed.pinned_at.is_none()
        && clean_meta(info)
        && json!(parsed) == *info
}

fn valid_sessions(frame: &Value, sid: Option<&str>, final_info: Option<&Value>) -> bool {
    if frame["kind"] != "sessions" || frame.as_object().map(|o| o.len()) != Some(2) {
        return false;
    }
    let Some(list) = frame["sessions"].as_array() else {
        return false;
    };
    match list.as_slice() {
        [] => final_info.is_none(),
        [info] => {
            let id = info["id"].as_str().unwrap_or_default();
            valid_info(info, id)
                && info["live"] == true
                && sid.is_none_or(|known| known == id)
                && final_info.is_none_or(|last| sid.is_some() && info == last)
        }
        _ => false,
    }
}

fn batch_sessions(frame: &Value, sid: Option<&str>, ids: &[u64], empty_open: bool) -> bool {
    if !valid_sessions(frame, sid, None) {
        return false;
    }
    !frame["sessions"].as_array().unwrap().is_empty()
        || (empty_open && matches!((sid, ids), (None, [2]) | (Some(_), [6])))
}

fn valid_notice(frame: &Value, sid: &str, ids: &[u64]) -> bool {
    let fields = frame.as_object().map(|o| o.len());
    if frame["kind"] == "history_changed" {
        let change = &frame["change"];
        let info = &change["session"];
        return ids == [6]
            && fields == Some(2 + usize::from(frame.get("total").is_some()))
            && frame.get("total").is_none_or(|n| n.as_u64() == Some(1))
            && change.as_object().map(|o| o.len()) == Some(2)
            && change["kind"] == "upserted"
            && valid_info(info, sid)
            && info["live"] == false;
    }
    if frame["kind"] != "event" || fields != Some(3) || frame["session_id"] != sid {
        return false;
    }
    let event = &frame["event"];
    let len = event.as_object().map(|o| o.len());
    match event["type"].as_str() {
        Some("queue") => {
            len == Some(2)
                && event["messages"].is_array()
                && ids.iter().any(|id| matches!(*id, 9 | 10 | 12 | 13))
        }
        Some("info") => {
            len == Some(2) && valid_info(&event["info"], sid) && event["info"]["live"] == true
        }
        Some("closed") => ids == [6] && len == Some(1),
        Some("reset") => {
            ids == [11]
                && *event
                    == json!({
                        "type":"reset", "messages":[], "more_before":false,
                        "total_messages":0, "start_seq":0
                    })
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseStep {
    Live,
    Upserted,
    Removed,
    Closed,
}

fn history_broadcast(
    frame: &Value,
    sid: Option<&str>,
    ids: &[u64],
    empty_open: &mut bool,
    step: &mut CloseStep,
) -> bool {
    use CloseStep::*;

    if frame["kind"] == "sessions" {
        if !batch_sessions(frame, sid, ids, *empty_open) {
            return false;
        }
        match *step {
            Live => {}
            Upserted if frame["sessions"].as_array().unwrap().is_empty() => *step = Removed,
            _ => return false,
        }
        *empty_open = false;
        return true;
    }
    if !sid.is_some_and(|id| valid_notice(frame, id, ids)) {
        return false;
    }
    let event = frame["event"]["type"].as_str();
    match (*step, frame["kind"].as_str(), event) {
        (Live, Some("history_changed"), _) => {
            *step = Upserted;
            *empty_open = true;
        }
        (Removed, _, Some("closed")) => *step = Closed,
        (Live, _, event) if event != Some("closed") => {}
        _ => return false,
    }
    true
}

fn history_replied(empty_open: &mut bool, id: u64) {
    // Only Hello queues its directory after the reply.
    match id {
        1 => *empty_open = true,
        2 | 15 => *empty_open = false,
        _ => {}
    }
}

fn busy_broadcast(frame: &Value, sid: &str, ids: &[u64], busy: &Value) -> bool {
    *frame == json!({"kind":"sessions", "sessions":[busy]})
        || (frame["event"]["type"] == "queue" && valid_notice(frame, sid, ids))
}

// Only a still-in-flight list from the prior state can precede this Info.
fn info_step(frame: &Value, sid: &str, expected: &Value, prior: Option<&Value>) -> Option<bool> {
    if *frame
        == json!({
            "kind":"event", "session_id":sid, "event":{"type":"info", "info":expected}
        })
    {
        Some(true)
    } else if prior.is_some_and(|info| *frame == json!({"kind":"sessions", "sessions":[info]})) {
        Some(false)
    } else {
        None
    }
}

// The debounced list is optional; neither of finish_run's Infos belongs to Undo.
fn undo_step(seen: usize, frame: &Value) -> Option<usize> {
    match (
        seen,
        frame["kind"].as_str(),
        frame["event"]["type"].as_str(),
    ) {
        (_, Some("sessions"), _) => Some(seen),
        (0, Some("event"), Some("reset")) => Some(1),
        (1, Some("event"), Some("info")) => Some(2),
        (2, Some("response"), _) => Some(3),
        _ => None,
    }
}

fn valid_snapshot(
    s: &Value,
    sid: &str,
    past: &Value,
    queued: &Value,
    busy: Option<&Value>,
) -> bool {
    s.as_object().map(|o| o.len()) == Some(8)
        && match busy {
            Some(expected) => expected["id"] == sid && s["info"] == *expected,
            None => valid_info(&s["info"], sid),
        }
        && s["info"]["live"] == true
        && s["info"]["attached"] == 1
        && s["messages"] == *past
        && s["queued"] == *queued
        && s["more_before"] == false
        && s["total_messages"] == 1
        && s["start_seq"] == 0
        && s["pending_permissions"] == json!([])
        && s["pending_questions"] == json!([])
}

fn prompt_tail<'a>(
    m: &'a ref_proto::Message,
    mid: &str,
    text: &str,
) -> Option<&'a [ref_proto::Part]> {
    let [ref_proto::Part::Text { text: body, time }, rest @ ..] = m.parts.as_slice() else {
        return None;
    };
    (!mid.is_empty()
        && m.id == mid
        && m.role == ref_proto::Role::User
        && m.source == ref_proto::MessageSource::Human
        && m.time_end.is_none()
        && m.model.is_none()
        && m.agent.is_none()
        && m.usage.is_none()
        && m.error.is_none()
        && m.goal_context.is_none()
        && body == text
        && *time == m.time)
        .then_some(rest)
}

fn prompt_matches(
    m: &ref_proto::Message,
    mid: &str,
    text: &str,
    image: Option<&ref_proto::ImageData>,
) -> bool {
    match (prompt_tail(m, mid, text), image) {
        (Some([]), None) => true,
        (Some([ref_proto::Part::Image { image, name: None }]), Some(sent)) => {
            image == sent
                && image.mime == "image/gif"
                && !image.data.is_empty()
                && image.id.is_none()
                && image.size.is_none()
        }
        _ => false,
    }
}

fn queued_ref(bytes: &[u8]) -> ref_proto::ImageData {
    ref_proto::ImageData {
        mime: "image/gif".into(),
        data: String::new(),
        id: Some(format!("blob:v1:{:x}", Sha256::digest(bytes))),
        size: Some(bytes.len() as u64),
    }
}

fn queued_matches(m: &ref_proto::Message, mid: &str, text: &str, bytes: &[u8]) -> bool {
    let Some([ref_proto::Part::Image { image, name: None }]) = prompt_tail(m, mid, text) else {
        return false;
    };
    let images = m.prompt_images();
    *image == queued_ref(bytes)
        && images.len() == 1
        && images[0].name.is_none()
        && images[0].image == *image
}

fn valid_stub(part: &Value, mid: &str, bytes: &[u8]) -> bool {
    *part
        == json!({
            "type":"image", "mime":"image/gif", "data":"", "name":null,
            "id":ref_proto::image_id(mid, 1, 0), "size":bytes.len()
        })
}

fn restored(result: &Value, text: &str, sent: Option<&ref_proto::ImageData>) -> bool {
    // NamedImage flattens the original image and omits an absent name.
    let images = match sent {
        Some(image) => json!([{"mime":image.mime, "data":image.data}]),
        None => json!([]),
    };
    result["text"] == text && result["images"] == images
}

#[cfg(target_os = "linux")]
fn history_tail(event: &Event, sid: &str, last: &Value, seen: bool) -> Option<bool> {
    match event {
        Event::Close(1001, reason) if reason == "ref-web is shutting down" => Some(true),
        Event::Text(text) if !seen => {
            valid_sessions(&history_json(text)?, Some(sid), Some(last)).then_some(false)
        }
        _ => None,
    }
}

#[cfg(target_os = "linux")]
async fn history_close(page: &mut Channel, sid: &str, final_info: &Value, end: Instant) {
    // Ping 14 fences RPCs, not the debounced list broadcast. One writer,
    // no further mutations and identical-list suppression bound the tail.
    for seen in [false, true] {
        let event = before(end, page.next_event()).await;
        let done = history_tail(&event, sid, final_info, seen).expect("unexpected history tail");
        assert!(Instant::now() < end);
        if done {
            return;
        }
    }
    unreachable!()
}

struct V8<'a> {
    path: HistoryPath,
    socket: HistorySocket,
    hub: &'a ref_server::Hub,
    sid: Option<String>,
    empty_open: bool,
    busy: Option<Value>,
    received_image: Option<Instant>,
    sent: Option<(&'a str, &'a ref_proto::ImageData)>,
}

impl V8<'_> {
    async fn read_text(&mut self, end: Instant) -> String {
        before(end, async {
            match &mut self.socket {
                HistorySocket::Direct(ws) => next_text(ws).await,
                HistorySocket::Bridge(page) => page.next_text().await,
            }
        })
        .await
    }

    async fn expect_info(&mut self, expected: &Value, prior: Option<&Value>, end: Instant) {
        assert!(!self.empty_open);
        loop {
            let text = self.read_text(end).await;
            let frame = history_json(&text).expect("invalid transition frame");
            let sid = self.sid.as_deref().unwrap();
            let done =
                info_step(&frame, sid, expected, prior).expect("unexpected transition frame");
            assert!(Instant::now() < end, "late transition frame");
            if done {
                return;
            }
        }
    }

    async fn rpc(&mut self, request: Value) -> Value {
        let ([reply], events) = self.exchange([request]).await;
        assert!(events.is_empty());
        reply
    }

    // Queue events precede their submit/remove replies. Image conversion can
    // reorder responses, so correlate the whole batch, not just the last id.
    async fn exchange<const N: usize>(&mut self, requests: [Value; N]) -> ([Value; N], Vec<Value>) {
        self.exchange_gated(requests, None).await
    }

    async fn exchange_gated<const N: usize>(
        &mut self,
        requests: [Value; N],
        mut gate: Option<(
            tokio::sync::oneshot::Receiver<()>,
            tokio::sync::oneshot::Sender<()>,
        )>,
    ) -> ([Value; N], Vec<Value>) {
        let path = self.path;
        let ids = requests.each_ref().map(|r| r["id"].as_u64().unwrap());
        let held_run = matches!(ids.as_slice(), [12] | [8, 9, 5] | [18] | [10] | [13]);
        assert_eq!(self.busy.is_some(), held_run);
        assert!(!held_run || !self.empty_open);
        let ops = requests
            .each_ref()
            .map(|r| r["op"].as_str().unwrap().to_owned());
        let gated = gate.is_some();
        if gated {
            assert!(path == HistoryPath::HeldReply && ids.as_slice() == [8, 9, 5]);
        }
        let past_id = if ids.as_slice() == [8, 9, 5] {
            let [get, prompt, _] = requests.as_slice() else {
                unreachable!()
            };
            let (text, image) = self.sent.unwrap();
            assert!(prompt["text"] == text && prompt["images"] == json!([image]));
            let key = get["image_id"].as_str().unwrap();
            Some(ref_proto::image_message_id(key).unwrap().to_owned())
        } else {
            assert!(self.sent.is_none());
            None
        };
        let mut release = None;
        for request in requests {
            let id = request["id"].as_u64().unwrap();
            let end = Instant::now() + STEP_TIMEOUT;
            let text = request.to_string();
            eprintln!("v8 {path:?} request id={id} bytes={}", text.len());
            let send = match &mut self.socket {
                HistorySocket::Direct(ws) => ws.as_mut().send(Message::text(text)),
                HistorySocket::Bridge(page) => {
                    let wire = page.seal(channel::Kind::Text, text.as_bytes());
                    page.ws.send(Message::binary(wire))
                }
            };
            before(end, send).await.unwrap();
            if let Some((held, resume)) = gate.take() {
                assert_eq!(id, 8);
                before(Instant::now() + STEP_TIMEOUT, held).await.unwrap();
                release = Some(resume);
            }
        }
        let mut replies: [Option<Value>; N] = [const { None }; N];
        let mut events = Vec::new();
        let mut step = CloseStep::Live;
        let mut undo_seen = 0;
        let mut deadline = Instant::now() + STEP_TIMEOUT;
        while replies.iter().any(Option::is_none) {
            let text = self.read_text(deadline).await;
            let received = Instant::now();
            assert!(received < deadline);
            let mut frame = history_json(&text).expect("invalid history frame");
            let bytes = text.len();
            drop(text);
            let fields = frame.as_object().unwrap().len();
            if ids.as_slice() == [11] {
                undo_seen = undo_step(undo_seen, &frame).expect("unexpected undo order");
                if frame["event"]["type"] == "info" {
                    let session = self.hub.session(self.sid.as_deref().unwrap()).unwrap();
                    assert!(
                        frame["event"]["info"] == json!(session.info()),
                        "undo info mismatch"
                    );
                }
            }
            if frame["kind"] != "response" {
                let valid = if let Some(busy) = &self.busy {
                    busy_broadcast(&frame, self.sid.as_deref().unwrap(), &ids, busy)
                } else {
                    history_broadcast(
                        &frame,
                        self.sid.as_deref(),
                        &ids,
                        &mut self.empty_open,
                        &mut step,
                    )
                };
                assert!(valid, "unexpected history broadcast");
                if frame["kind"] == "sessions" {
                    if let Some(id) = frame["sessions"][0]["id"].as_str() {
                        self.sid.get_or_insert_with(|| id.to_owned());
                    }
                } else if frame["event"]["type"] == "queue" {
                    assert!(events.is_empty());
                    eprintln!("v8 {path:?} queue bytes={bytes}");
                    events.push(frame);
                }
                assert!(Instant::now() < deadline);
                continue;
            }
            let id = frame["id"].as_u64().unwrap();
            if id == 6 {
                assert_eq!(step, CloseStep::Closed);
            }
            let index = ids.iter().position(|&expected| expected == id).unwrap();
            assert!(frame["ok"] == true);
            if id == 8 && path != HistoryPath::Direct {
                assert_eq!(fields, 4);
            } else {
                assert_eq!(fields, 5);
                assert!(frame.get("error") == Some(&Value::Null));
            }
            assert!(frame.get("result").is_some());
            let result = frame["result"].take();
            let keys: &[&str] = match ops[index].as_str() {
                "hello" => &[
                    "server_version",
                    "protocol",
                    "instance",
                    "cwd",
                    "restore_offer",
                ],
                "create_session" => &["session"],
                "list_sessions" => &["sessions"],
                "attach" => &["snapshot"],
                "get_image" => &["image"],
                "messages" => &["messages", "more_before", "start_seq", "end_seq"],
                "close" | "ping" => &[],
                "list_history" => &["sessions", "total"],
                "prompt" => &["queued", "message_id"],
                "undo" => &["text", "images"],
                "remove_queued" => &["removed", "text", "images"],
                _ => panic!("unknown history response"),
            };
            assert_eq!(result.as_object().unwrap().len(), keys.len());
            assert!(keys.iter().all(|key| result.get(*key).is_some()));
            if id == 1 {
                assert!(clean_meta(&result));
                assert!(result["server_version"].is_string() && result["cwd"].is_string());
                assert!(result["instance"].is_null() && result["restore_offer"].is_null());
            }
            if id == 2 {
                let id = result["session"]["id"].as_str().unwrap();
                let known = self.sid.get_or_insert_with(|| id.to_owned());
                assert!(known.as_str() == id);
                assert!(valid_info(&result["session"], id) && result["session"]["live"] == true);
            }
            if matches!(id, 3 | 7) {
                let list = result["sessions"].as_array().unwrap();
                assert_eq!(list.len(), 1);
                assert!(valid_info(&list[0], self.sid.as_deref().unwrap()));
                assert!(list[0]["live"] == (id == 3));
            }
            if matches!(id, 5 | 16 | 17) {
                assert!(result["start_seq"] == 0 && result["end_seq"] == 1);
                assert!(result["more_before"] == false);
            }
            if id == 8 {
                assert!(release.is_none() && self.received_image.replace(received).is_none());
            }
            if matches!(id, 9 | 10 | 12 | 13) {
                assert_eq!(events.len(), 1);
            }
            if id == 9 {
                assert!(result["queued"] == true);
                let mid = result["message_id"].as_str().unwrap();
                assert!(events[0]["event"]["messages"][1]["id"] == mid);
            }
            eprintln!("v8 {path:?} response id={id} bytes={bytes}");
            assert!(replies[index].replace(result).is_none());
            history_replied(&mut self.empty_open, id);
            if let [None, Some(queued), Some(page)] = replies.as_slice()
                && let Some(resume) = release.take()
            {
                let session = self.hub.session(self.sid.as_deref().unwrap()).unwrap();
                let mut queue = session.lock().queue.clone();
                assert_eq!(queue.len(), 2);
                let (text, image) = self.sent.unwrap();
                let mid = queued["message_id"].as_str().unwrap();
                let past_id = past_id.as_deref().unwrap();
                assert!(mid != queue[0].id && mid != past_id && queue[0].id != past_id);
                assert!(prompt_matches(&queue[0], &queue[0].id, "first", None));
                let b = queued_gif();
                assert!(*image == ref_proto::ImageData::new("image/gif", STANDARD.encode(&b)));
                assert!(queued_matches(&queue[1], mid, text, &b));
                let stub = &events[0]["event"]["messages"][1]["parts"][1];
                assert!(valid_stub(stub, mid, &b));
                for message in &mut queue {
                    message.strip_image_data();
                }
                assert!(events[0]["event"]["messages"] == json!(queue));
                drop(queue);
                let mut past = session.lock().messages.clone();
                assert_eq!(past.len(), 1);
                let original = ref_proto::ImageData::new("image/gif", STANDARD.encode(GIF));
                assert!(prompt_matches(&past[0], past_id, text, Some(&original)));
                assert!(valid_stub(&page["messages"][0]["parts"][1], past_id, GIF));
                past[0].strip_image_data();
                assert!(page["messages"] == json!(past));
                assert!(Instant::now() < deadline);
                resume.send(()).unwrap();
            }
            assert!(Instant::now() < deadline);
            deadline = Instant::now() + STEP_TIMEOUT;
        }
        (replies.map(Option::unwrap), events)
    }
}

fn check_queue(events: Vec<Value>, sid: &str, expected: &Value) {
    assert_eq!(events.len(), 1);
    assert!(events[0]["session_id"] == sid);
    assert!(events[0]["event"]["messages"] == *expected);
}

async fn history_round(path: HistoryPath) {
    use tokio::sync::oneshot;

    const TOKEN: &str = "history-test-only";
    let env = Env::new("v8-history");
    let (running, _) = real_backend(&env, TOKEN).await;
    let listener = if path == HistoryPath::HeldReply {
        Some(TcpListener::bind((LOOPBACK, 0)).await.unwrap())
    } else {
        None
    };
    let addr = listener
        .as_ref()
        .map_or(running.addr, |l| l.local_addr().unwrap());
    let url = format!("ws://{addr}/");
    let mut web = if path != HistoryPath::Direct {
        Some(env.start(&["--server", &url, "--token", TOKEN]).await)
    } else {
        None
    };
    let (gate, relay) = if let Some(listener) = listener {
        let (held, ready) = oneshot::channel();
        let (release, wait) = oneshot::channel();
        let task = tokio::spawn(relay_history(listener, running.addr, TOKEN, 8, held, wait));
        (Some((ready, release)), Some(task))
    } else {
        (None, None)
    };
    let socket = before(Instant::now() + STEP_TIMEOUT, async {
        match &web {
            Some(web) => {
                let ws = web
                    .try_ws_with_config(Some(web.origin()), None, Some(wide_window()))
                    .await
                    .unwrap();
                let page = Channel::sign_in(ws, &web.key).await.unwrap();
                assert_eq!(page.info["image_get_v1"], true);
                HistorySocket::Bridge(Box::new(page))
            }
            None => {
                let stream = tokio::net::TcpStream::connect(running.addr).await.unwrap();
                let (ws, _) = tokio_tungstenite::client_async_with_config(
                    format!("{url}?token={TOKEN}"),
                    TestStream::Plain(stream),
                    Some(wide_window()),
                )
                .await
                .unwrap();
                HistorySocket::Direct(Box::new(ws))
            }
        }
    })
    .await;
    // Freeze both prompts before sending anything. Identical sizes and MIME
    // types make a substitution invisible to a stub-only comparison.
    let size = if cfg!(debug_assertions) {
        128 << 10
    } else {
        20 << 20
    };
    const LINE: &str = "记录 abc ";
    let text = LINE.repeat(size / LINE.len() + 1);
    let image = ref_proto::ImageData::new("image/gif", STANDARD.encode(GIF));
    let b = queued_gif();
    assert!(b.len() == GIF.len() && b != GIF);
    let b_image = ref_proto::ImageData::new("image/gif", STANDARD.encode(&b));
    let mut client = V8 {
        path,
        socket,
        hub: &running.hub,
        sid: None,
        empty_open: false,
        busy: None,
        received_image: None,
        sent: None,
    };
    let cwd = env.dir.to_string_lossy();
    let hello = json!({
        "op":"hello", "id":1, "client":"ref-web-test", "cwd":cwd, "version":8
    });
    assert_eq!(client.rpc(hello).await["protocol"], 8);
    assert!(client.empty_open);
    let created = client
        .rpc(json!({"id":2,"op":"create_session","cwd":cwd}))
        .await;
    assert!(!client.empty_open);
    let sid = created["session"]["id"].as_str().unwrap();
    let sessions = client.rpc(json!({"id":3,"op":"list_sessions"})).await;
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1);
    assert!(sessions["sessions"][0]["id"] == sid);

    // One real message can exceed the nominal page budget. No wire padding.
    let mut message = user_message(
        ref_proto::MessageSource::Human,
        text.clone(),
        vec![image.clone()],
    );
    assert!(prompt_matches(&message, &message.id, &text, Some(&image)));
    let live = running.hub.session(sid).unwrap();
    live.lock().messages.push(message.clone());
    ref_server::ops::persist(&running.hub, &live);
    message.strip_image_data();
    let expected = json!([message]);
    let message_id = message.id;
    assert!(valid_stub(&expected[0]["parts"][1], &message_id, GIF));
    drop(message.parts);
    let attach = json!({"id":4,"op":"attach","session_id":sid,"foreground":true});
    let range = json!({"id":5,"op":"messages","session_id":sid,"start_seq":0,"end_seq":1});
    for reopened in [false, true] {
        if reopened {
            client
                .rpc(json!({"id":6,"op":"close","session_id":sid}))
                .await;
            assert!(running.hub.session(sid).is_none());
            running.hub.store.flush().unwrap();
            let history = client.rpc(json!({"id":7,"op":"list_history"})).await;
            assert!(history["total"] == 1);
            assert_eq!(history["sessions"].as_array().unwrap().len(), 1);
            assert!(history["sessions"][0]["id"] == sid);
        }
        let mut open = attach.clone();
        open["id"] = (if reopened { 15 } else { 4 }).into();
        let attached = client.rpc(open).await;
        assert!(!client.empty_open);
        let snapshot = &attached["snapshot"];
        assert!(valid_snapshot(snapshot, sid, &expected, &json!([]), None));
        drop(attached);
        {
            let session = running.hub.session(sid).unwrap();
            let state = session.lock();
            assert_eq!(state.messages.len(), 1);
            assert!(prompt_matches(
                &state.messages[0],
                &message_id,
                &text,
                Some(&image)
            ));
        }
        let mut read = range.clone();
        read["id"] = (if reopened { 17 } else { 16 }).into();
        let page = client.rpc(read).await;
        assert!(page["start_seq"] == 0 && page["end_seq"] == 1);
        assert!(page["messages"] == expected);
    }
    let reopened = running.hub.session(sid).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&live, &reopened));
    drop(live);
    let idle = json!(reopened.info());
    assert!(valid_info(&idle, sid) && idle["live"] == true && idle["attached"] == 1);
    let end = Instant::now() + STEP_TIMEOUT;
    let busy = Busy::start(&running.hub, &reopened);
    let active = busy.info(&idle);
    client.expect_info(&active, Some(&idle), end).await;
    client.busy = Some(active.clone());
    let first_prompt = json!({"id":12,"op":"prompt","session_id":sid,"text":"first"});
    let ([head], events) = client.exchange([first_prompt]).await;
    let first_item = {
        let state = reopened.lock();
        assert_eq!(state.queue.len(), 1);
        state.queue[0].clone()
    };
    assert!(head["queued"] == true);
    assert!(first_item.id != message_id);
    assert!(prompt_matches(
        &first_item,
        head["message_id"].as_str().unwrap(),
        "first",
        None
    ));
    check_queue(events, sid, &json!([first_item]));
    let get = json!({
        "id":8,"op":"get_image","session_id":sid,"image_id":ref_proto::image_id(&message_id, 1, 0)
    });
    let prompt = json!({"id":9,"op":"prompt","session_id":sid,"text":text,"images":[b_image]});
    client.sent = Some((&text, &b_image));
    // Send the large prompt before asking for a large range in the other direction.
    let started = Instant::now();
    let batch = client.exchange_gated([get, prompt, range], gate);
    let limit = Duration::from_secs(60);
    let ([got, queued, page], events) = before(started + limit, batch).await;
    client.sent = None;
    assert!(page["messages"] == expected);
    drop(page);
    if let Some(web) = &web {
        assert_eq!(got["image"].as_object().unwrap().len(), 6);
        let link: Link =
            serde_json::from_value(got["image"].clone()).unwrap_or_else(|_| panic!("invalid link"));
        for hex in [&link.scope, &link.object, &link.bind] {
            assert_eq!(hex.len(), 64);
            assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        }
        assert_eq!(link.mime, "image/gif");
        assert_eq!(link.size, GIF.len());
        assert_eq!(link.ttl_ms, 30_000);
        let received = client.received_image.unwrap();
        let cookie = before(received + STEP_TIMEOUT, link.bind(web)).await;
        before(
            Instant::now() + STEP_TIMEOUT,
            first(link.get(web, &cookie), GIF),
        )
        .await;
    } else {
        assert!(got["image"] == json!(image));
    }
    assert!(queued["queued"] == true);
    let mid = queued["message_id"].as_str().unwrap();
    assert!(mid != first_item.id && mid != message_id);
    let mut waiting = {
        let state = reopened.lock();
        assert_eq!(state.queue.len(), 2);
        assert!(prompt_matches(
            &state.queue[0],
            &first_item.id,
            "first",
            None
        ));
        state.queue[1].clone()
    };
    assert!(queued_matches(&waiting, mid, &text, &b));
    waiting.strip_image_data();
    let full = json!([first_item, waiting]);
    assert!(valid_stub(&full[1]["parts"][1], mid, &b));
    drop(waiting);
    check_queue(events, sid, &full);
    let mut final_attach = attach;
    final_attach["id"] = 18.into();
    let attached = client.rpc(final_attach).await;
    assert!(valid_snapshot(
        &attached["snapshot"],
        sid,
        &expected,
        &full,
        Some(&active)
    ));
    drop(attached);
    drop(full);
    drop(expected);
    // Attach enqueues its reply before emitting the session Info.
    client
        .expect_info(&active, Some(&active), Instant::now() + STEP_TIMEOUT)
        .await;

    let remove = json!({"id":10,"op":"remove_queued","session_id":sid,"message_id":mid});
    let ([removed], events) = client.exchange([remove]).await;
    check_queue(events, sid, &json!([first_item]));
    assert!(removed["removed"] == true);
    assert!(restored(&removed, &text, Some(&b_image)));
    assert!(removed["images"] == json!([b_image]));
    drop(removed);
    {
        let state = reopened.lock();
        assert_eq!(state.queue.len(), 1);
        assert!(prompt_matches(
            &state.queue[0],
            &first_item.id,
            "first",
            None
        ));
    }
    let remove = json!({"id":13,"op":"remove_queued","session_id":sid,"message_id":first_item.id});
    let ([removed], events) = client.exchange([remove]).await;
    check_queue(events, sid, &json!([]));
    assert!(removed["removed"] == true);
    assert!(restored(&removed, "first", None));
    assert!(reopened.lock().queue.is_empty());
    // set_status(Idle) and the final emit_info share the same session lock.
    let end = Instant::now() + STEP_TIMEOUT;
    busy.finish(end).await;
    client.expect_info(&idle, Some(&active), end).await;
    client.expect_info(&idle, None, end).await;
    client.busy = None;
    let undo = json!({"id":11,"op":"undo","session_id":sid,"message_id":message_id});
    let input = client.rpc(undo).await;
    assert!(restored(&input, &text, Some(&image)));
    drop(input);
    assert!(reopened.lock().messages.is_empty());
    // Fence duplicates through this reply only, not through an unbounded future.
    let pong = client.rpc(json!({"id":14,"op":"ping"})).await;
    assert!(pong == json!({}));
    let final_info = json!(reopened.info());
    assert!(valid_info(&final_info, sid));
    assert!(final_info["live"] == true && final_info["attached"] == 1);
    let end = Instant::now() + STEP_TIMEOUT;
    before(end, async {
        match &mut client.socket {
            HistorySocket::Direct(ws) => ws.as_mut().close(None).await.unwrap(),
            HistorySocket::Bridge(page) => {
                #[cfg(target_os = "linux")]
                {
                    tokio::join!(
                        stop_bridge_until(&env, web.as_mut().unwrap(), false, Some(end), None),
                        history_close(page, sid, &final_info, end)
                    );
                }
                #[cfg(not(target_os = "linux"))]
                page.ws.close(None).await.unwrap();
            }
        }
        if let Some(relay) = relay {
            before(end, relay).await.unwrap();
        }
        // The Hub removes the attachment in finish; a Close reply is not promised.
        before(
            end,
            wait_until("history detach", || reopened.lock().info.attached == 0),
        )
        .await;
    })
    .await;
    drop(client);
    #[cfg(not(target_os = "linux"))]
    if let Some(web) = web.as_mut() {
        // Page initiated close above. Explicit child cleanup, not a signal test.
        web.kill_hard();
    }
    drop(web);
    drop(reopened);
    running.hub.shutdown.cancel();
    before(Instant::now() + STEP_TIMEOUT, running.task)
        .await
        .unwrap();
    // These are store barriers, not joins of every detached server thread.
    running.hub.store.flush().unwrap();
    running.hub.store.close().unwrap();
    drop(running.hub);
}

#[tokio::test]
async fn v8_history_queue_and_restored_input() {
    let _serial = LARGE_CASE.lock().await;
    // Small controls, outside the timed exchanges. Exercise the same predicates
    // as the real frames, including decoded keys hidden by ordinary Value parsing.
    for bad in [
        r#"{"a":[{"data":1,"d\u0061ta":0}]}"#,
        "{}{}",
        "[]",
        r#"{"n":0.5}"#,
    ] {
        assert!(history_json(bad).is_none());
    }
    let disguised = history_json(r#"{"extra":[{"im\u0061ges":[]}]}"#).unwrap();
    assert!(!clean_meta(&disguised));
    let info = json!({
        "id":"s", "name":"n", "title":"", "agent":"a", "cwd":"/",
        "model":{"provider":"p","model":"m"}, "created_at":1, "updated_at":2,
        "status":{"state":"idle"}, "live":true, "attached":1, "parent":null,
        "must_report":false, "context":ref_proto::ContextUsage::default()
    });
    let sessions = json!({"kind":"sessions","sessions":[info]});
    let tail = |v: &Value| valid_sessions(v, Some("s"), Some(&info));
    assert!(tail(&sessions));
    let empty = json!({"kind":"sessions","sessions":[]});
    assert!(!tail(&empty));
    let sid = Some("s");
    assert!(batch_sessions(&empty, None, &[2], true));
    assert!(!batch_sessions(&empty, None, &[2], false));
    assert!(!batch_sessions(&empty, None, &[1], true));
    assert!(!batch_sessions(&empty, sid, &[2], true));
    assert!(batch_sessions(&empty, sid, &[6], true));
    assert!(!batch_sessions(&empty, sid, &[6], false));
    assert!(!batch_sessions(&empty, None, &[6], true));
    for id in [3, 4, 7, 15, 16, 17, 12, 18, 10, 13, 11, 14] {
        assert!(!batch_sessions(&empty, sid, &[id], false));
        assert!(!batch_sessions(&empty, None, &[id], true));
        assert!(!batch_sessions(&empty, sid, &[id], true));
    }
    assert!(!batch_sessions(&empty, sid, &[8, 9, 5], true));
    assert!(!batch_sessions(&empty, sid, &[6, 7], true));
    assert!(batch_sessions(&sessions, None, &[2], true));
    assert!(batch_sessions(&sessions, sid, &[14], false));
    assert!(!batch_sessions(&sessions, Some("other"), &[15], true));
    let double = json!({"kind":"sessions","sessions":[info,info]});
    assert!(!batch_sessions(&double, sid, &[15], true) && !tail(&double));
    for (key, value) in [
        ("id", json!("other")),
        ("attached", json!(0)),
        ("data", json!(1)),
    ] {
        let mut wrong = sessions.clone();
        wrong["sessions"][0][key] = value;
        assert!(!tail(&wrong));
    }
    #[cfg(target_os = "linux")]
    {
        let close = Event::Close(1001, "ref-web is shutting down".into());
        let notice = Event::Text(sessions.to_string());
        let check = |event: &Event, seen| history_tail(event, "s", &info, seen);
        assert!(check(&close, false) == Some(true) && check(&close, true) == Some(true));
        assert!(check(&notice, false) == Some(false) && check(&notice, true).is_none());
        for bad in [
            Event::Text(empty.to_string()),
            Event::Text(json!({"kind":"response","id":8}).to_string()),
            Event::Text(json!({"kind":"response","id":14}).to_string()),
            Event::Binary(vec![]),
            Event::Close(1001, String::new()),
            Event::Close(1011, String::new()),
        ] {
            assert!(check(&bad, false).is_none());
        }
    }
    let a = ref_proto::ImageData::new("image/gif", STANDARD.encode(GIF));
    let b = ref_proto::ImageData::new("image/gif", STANDARD.encode(queued_gif()));
    for image in [&a, &b] {
        let mut leak = info.clone();
        leak["title"] = format!("before{}after", image.data).into();
        assert!(!valid_info(&leak, "s"));
        assert!(!clean_meta(&json!({(image.data.clone()):null})));
    }
    let mut disk = info.clone();
    disk["live"] = false.into();
    disk["attached"] = 0.into();
    let change = json!({"kind":"upserted","session":disk});
    let mut changed = json!({"kind":"history_changed","change":change,"total":1});
    assert!(valid_notice(&changed, "s", &[6]));

    // Each step is (batch id, broadcast or None for success, expected window).
    // A rejection ends the sequence at the first bad frame, in the current batch.
    let check = |known: Option<&str>,
                 steps: &[(u64, Option<&Value>, bool)],
                 reject: Option<(&[u64], &Value)>| {
        let mut open = false;
        let mut step = CloseStep::Live;
        for &(id, notice, expected) in steps {
            if let Some(frame) = notice {
                assert!(history_broadcast(frame, known, &[id], &mut open, &mut step));
            } else {
                history_replied(&mut open, id);
                if id == 6 {
                    assert_eq!(step, CloseStep::Closed);
                }
                step = CloseStep::Live;
            }
            assert_eq!(open, expected, "history window in batch {id}");
        }
        if let Some((ids, bad)) = reject {
            let before = (open, step);
            assert!(!history_broadcast(bad, known, ids, &mut open, &mut step));
            assert_eq!((open, step), before);
        }
    };
    let r1 = (1, None, true);
    let e2 = (2, Some(&empty), false);
    let r2 = (2, None, false);
    check(None, &[r1, e2, r2], None);
    check(None, &[r1, e2], Some((&[2], &empty)));
    check(None, &[r1, r2], None);

    let closed = json!({"kind":"event","session_id":"s","event":{"type":"closed"}});
    let live = json!({"kind":"event","session_id":"s","event":{"type":"info","info":info}});
    let u = (6, Some(&changed), true);
    let e6 = (6, Some(&empty), false);
    let c = (6, Some(&closed), false);
    let i = (15, Some(&live), false);
    let r6 = (6, None, false);
    let r7 = (7, None, false);
    let r15 = (15, None, false);
    check(sid, &[u, e6, c, r6, r7, i, r15], None);
    check(sid, &[], Some((&[6], &closed)));
    check(sid, &[], Some((&[6], &empty)));
    check(sid, &[u], Some((&[6], &closed)));
    check(sid, &[u], Some((&[6], &changed)));
    check(sid, &[u], Some((&[6], &sessions)));
    check(sid, &[u, e6], Some((&[6], &empty)));
    check(sid, &[u, e6, c], Some((&[6], &closed)));
    check(sid, &[u, e6, c], Some((&[6], &changed)));
    check(sid, &[u, e6, c], Some((&[6], &empty)));
    check(sid, &[u, e6, c, r6], Some((&[7], &empty)));
    check(sid, &[u, e6, c, r6, r7], Some((&[15], &empty)));
    check(sid, &[u, e6, c, r6, r7, i], Some((&[15], &empty)));
    let single = (15, Some(&sessions), false);
    check(sid, &[u, e6, c, r6, r7, single], Some((&[15], &empty)));
    for ids in [&[17][..], &[8, 9, 5], &[14]] {
        check(sid, &[u, e6, c, r6, r7, r15], Some((ids, &empty)));
    }
    check(sid, &[u, e6, c, r6], Some((&[7], &changed)));
    let mut wrong = closed.clone();
    wrong["session_id"] = "other".into();
    check(sid, &[u, e6], Some((&[6], &wrong)));
    let mut wrong = changed.clone();
    wrong["change"]["session"]["id"] = "other".into();
    check(sid, &[], Some((&[6], &wrong)));
    let mut wrong = live.clone();
    wrong["session_id"] = "other".into();
    check(sid, &[u, e6, c, r6, r7], Some((&[15], &wrong)));
    changed["change"]["session"]["model"]["extra"] = json!(a);
    assert!(!valid_notice(&changed, "s", &[6]));
    check(sid, &[], Some((&[6], &changed)));
    for (id, event) in [
        (6, json!({"type":"closed"})),
        (15, json!({"type":"info","info":info})),
        (11, json!({"type":"info","info":info})),
        (
            11,
            json!({"type":"reset","messages":[],"more_before":false,"total_messages":0,"start_seq":0}),
        ),
    ] {
        let mut frame = json!({"kind":"event","session_id":"s","event":event});
        assert!(valid_notice(&frame, "s", &[id]));
        assert!(!valid_notice(&frame, "other", &[id]));
        frame["event"]["extra"] = json!(b);
        assert!(!valid_notice(&frame, "s", &[id]));
    }
    let mut m = user_message(ref_proto::MessageSource::Human, "x".into(), vec![a.clone()]);
    assert!(prompt_matches(&m, &m.id, "x", Some(&a)));
    assert!(!prompt_matches(&m, &m.id, "x", Some(&b)));
    assert!(!prompt_matches(&m, &m.id, "y", Some(&a)));
    let mut reply = json!({"text":"x", "images":m.prompt_images()});
    assert!(restored(&reply, "x", Some(&a)) && !restored(&reply, "x", Some(&b)));
    assert!(!restored(&reply, "x", None));
    reply["images"][0]["name"] = Value::Null;
    assert!(!restored(&reply, "x", Some(&a)));
    reply["images"] = json!([a, b]);
    assert!(!restored(&reply, "x", Some(&a)));
    m.parts.swap(0, 1);
    assert!(!prompt_matches(&m, &m.id, "x", Some(&a)));
    m.parts.swap(0, 1);
    m.strip_image_data();
    let past = json!([m]);
    let stub = &past[0]["parts"][1];
    assert!(valid_stub(stub, &m.id, GIF));
    let snapshot = json!({
        "info":info, "messages":past, "queued":past, "total_messages":1, "start_seq":0,
        "more_before":false, "pending_permissions":[], "pending_questions":[]
    });
    assert!(valid_snapshot(&snapshot, "s", &past, &past, None));
    for (key, value) in [
        ("mime", json!("image/png")),
        ("size", json!(0)),
        ("id", json!("other")),
        ("name", json!("x")),
        ("data", json!(a.data)),
    ] {
        let mut wrong = stub.clone();
        wrong[key] = value;
        assert!(!valid_stub(&wrong, &m.id, GIF));
        for field in ["messages", "queued"] {
            let mut wrong_snapshot = snapshot.clone();
            wrong_snapshot[field][0]["parts"][1] = wrong.clone();
            assert!(!valid_snapshot(&wrong_snapshot, "s", &past, &past, None));
        }
    }

    let bytes = queued_gif();
    let private = queued_ref(&bytes);
    let prompt = |image| user_message(ref_proto::MessageSource::Human, "x".into(), vec![image]);
    let mut waiting = prompt(private.clone());
    assert!(queued_matches(&waiting, &waiting.id, "x", &bytes));
    assert!(!prompt_matches(&waiting, &waiting.id, "x", Some(&private)));
    for wrong in [queued_ref(GIF), b.clone()] {
        let item = prompt(wrong);
        assert!(!queued_matches(&item, &item.id, "x", &bytes));
    }
    waiting.strip_image_data();
    let mut public = json!(waiting.parts[1]);
    assert!(valid_stub(&public, &waiting.id, &bytes));
    public["id"] = json!(private.id);
    assert!(!valid_stub(&public, &waiting.id, &bytes));
    reply["images"] = json!([b]);
    assert!(restored(&reply, "x", Some(&b)));
    for wrong in [json!(private), json!(a), json!(waiting.prompt_images()[0])] {
        reply["images"] = json!([wrong]);
        assert!(!restored(&reply, "x", Some(&b)));
    }

    let mut active = info.clone();
    active["status"] = json!({"state":"busy"});
    active["busy_since"] = 3.into();
    let list = json!({"kind":"sessions", "sessions":[active]});
    let mut started = live.clone();
    started["event"]["info"] = active.clone();
    assert!(!valid_info(&active, "s") && !tail(&list));
    assert!(busy_broadcast(&list, "s", &[12], &active));
    for wrong in [&empty, &sessions, &live, &started] {
        assert!(!busy_broadcast(wrong, "s", &[12], &active));
    }
    let mut attached = snapshot.clone();
    attached["info"] = active.clone();
    assert!(valid_snapshot(&attached, "s", &past, &past, Some(&active)));
    assert!(!valid_snapshot(&attached, "s", &past, &past, None));
    assert!(!valid_snapshot(&snapshot, "s", &past, &past, Some(&active)));
    assert!(info_step(&sessions, "s", &active, Some(&info)) == Some(false));
    assert!(info_step(&started, "s", &active, Some(&info)) == Some(true));
    assert!(info_step(&live, "s", &active, Some(&info)).is_none());
    assert!(info_step(&list, "s", &info, Some(&active)) == Some(false));
    assert!(info_step(&list, "s", &info, None).is_none());
    assert!(info_step(&live, "s", &info, None) == Some(true));
    let reset = json!({"kind":"event", "event":{"type":"reset"}});
    let response = json!({"kind":"response", "id":11});
    assert!(info_step(&reset, "s", &info, None).is_none());
    assert!(undo_step(0, &live).is_none());
    assert!(undo_step(0, &reset) == Some(1));
    assert!(undo_step(1, &response).is_none());
    assert!(undo_step(1, &live) == Some(2));
    assert!(undo_step(2, &live).is_none());
    assert!(undo_step(2, &response) == Some(3));

    history_round(HistoryPath::Direct).await;
    history_round(HistoryPath::Bridge).await;
    history_round(HistoryPath::HeldReply).await;
}

// These Prompt cases require the attachment backend and its original-v1 response.
// The queue supplies only the slot; its internal reference is not the original.
fn queued_image_id(session: &Session, mid: &str) -> String {
    let state = session.lock();
    let message = state.queue.front().unwrap();
    assert!(message.id == mid);
    let part = message
        .parts
        .iter()
        .position(|p| matches!(p, ref_proto::Part::Image { .. }));
    let id = ref_proto::image_id(mid, part.unwrap(), 0);
    assert!(message.image(&id).is_some());
    id
}

async fn gap_links(web: &Web, a: &mut Channel, get: &Value, info: &Value) -> (Link, String) {
    let result = observed_rpc(a, get.clone(), Some(info)).await;
    let bound = Link::from_result(&result, GIF.len());
    let cookie = bound.bind(web).await;
    let result = observed_rpc(a, get.clone(), Some(info)).await;
    let unused = Link::from_result(&result, GIF.len());
    assert!(unused.path() == bound.path() && unused.bind != bound.bind);
    (unused, cookie)
}

async fn gap_withdrawal(
    web: &Web,
    a: &mut Channel,
    b: &mut Channel,
    session: &std::sync::Arc<Session>,
) {
    let sid = session.id.as_str();
    let watch = real_rpc(a, json!({"id":8,"op":"watch_all","enabled":false})).await;
    assert!(watch["sessions"][0]["id"] == sid);

    // Hand-injected inline history, deliberately byte-identical to the upload.
    let image = ref_proto::ImageData::new("image/gif", STANDARD.encode(GIF));
    let history = user_message(
        ref_proto::MessageSource::Human,
        "history".into(),
        vec![image.clone()],
    );
    let hid = history.id.clone();
    session.lock().messages.push(history);
    let attach = json!({"id":9,"op":"attach","session_id":sid,"foreground":true});
    let initial = real_rpc(a, attach.clone()).await;
    let info = &initial["snapshot"]["info"];
    assert!(info["id"] == sid && info["live"] == true);
    assert!(initial["snapshot"]["queued"] == json!([]));
    assert!(initial["snapshot"]["messages"][0]["id"] == hid);
    real_rpc(a, json!({"id":10,"op":"detach","session_id":sid})).await;

    let prompt = json!({
        "id":11,"op":"prompt","session_id":sid,"text":"in gap","images":[image]
    });
    let queued = observed_rpc(a, prompt, Some(info)).await;
    assert_eq!(queued["queued"], true);
    let mid = queued["message_id"].as_str().unwrap();
    assert!(mid != hid.as_str());
    let image_id = queued_image_id(session, mid);
    let get = json!({"id":12,"op":"get_image","session_id":sid,"image_id":image_id});
    let history = json!({
        "id":13,"op":"get_image","session_id":sid,"image_id":ref_proto::image_id(&hid, 1, 0)
    });
    let start = Instant::now();
    let (unused, cookie) = gap_links(web, a, &get, info).await;
    let tag = resource_get(unused.get(web, &cookie), GIF, None).await;
    resource_get(unused.get(web, &cookie), GIF, Some(&tag)).await;
    let (past, same_cookie) = gap_links(web, a, &history, info).await;
    assert!(same_cookie == cookie);
    assert!(past.scope == unused.scope && past.object != unused.object);
    let past_tag = first(past.get(web, &cookie), GIF).await;
    assert!(past_tag != tag);
    revalidate(past.get(web, &cookie), &past_tag).await;

    let remove = json!({"id":3,"op":"remove_queued","session_id":sid,"message_id":mid});
    let removed = real_rpc(b, remove).await;
    assert!(removed["removed"] == true);
    assert!(restored(&removed, "in gap", Some(&image)));
    // B's success alone cannot invalidate the grant on unobserving A.
    assert!(resource_get(unused.get(web, &cookie), GIF, None).await == tag);
    let attached = observed_rpc(a, attach.clone(), Some(info)).await;
    same_projection(&attached["snapshot"]["info"], info);
    assert!(attached["snapshot"]["queued"] == json!([]));
    assert!(attached["snapshot"]["messages"][0]["id"] == hid);
    revoked(web, &unused, &cookie, &tag).await;
    revoked(web, &past, &cookie, &past_tag).await;
    assert!(start.elapsed() < STEP_TIMEOUT);

    let result = real_rpc(a, history.clone()).await;
    let fresh = Link::from_result(&result, GIF.len());
    assert!(fresh.object != past.object && fresh.object != unused.object);
    let fresh_tag = first(fresh.get(web, &cookie), GIF).await;
    assert!(fresh_tag != past_tag);
    let known = real_rpc(a, attach).await;
    same_projection(&known["snapshot"]["info"], info);
    assert!(known["snapshot"]["queued"] == json!([]));

    // Drive a real queue back to empty under continuous coverage.
    let prompt = json!({"id":4,"op":"prompt","session_id":sid,"text":"next"});
    let next = real_rpc(b, prompt).await;
    assert_eq!(next["queued"], true);
    let remove = json!({
        "id":5,"op":"remove_queued","session_id":sid,"message_id":next["message_id"]
    });
    assert_eq!(real_rpc(b, remove).await["removed"], true);
    for count in [1, 0] {
        loop {
            let frame: Value = serde_json::from_str(&a.next_text().await).unwrap();
            let session_event = frame["kind"] == "event" && frame["session_id"] == sid;
            if session_event && frame["event"]["type"] == "queue" {
                let messages = frame["event"]["messages"].as_array().unwrap();
                assert_eq!(messages.len(), count);
                if count == 1 {
                    assert!(messages[0]["id"] == next["message_id"]);
                }
                break;
            }
            check_gap_frame(&frame, info);
        }
    }
    assert!(fresh.bind(web).await == cookie);
    revalidate(fresh.get(web, &cookie), &fresh_tag).await;
    let result = real_rpc(a, history).await;
    let again = Link::from_result(&result, GIF.len());
    assert!(again.object == fresh.object && again.bind != fresh.bind);
    revalidate(again.get(web, &cookie), &fresh_tag).await;
}

#[tokio::test]
async fn real_cross_tab_queue_withdrawal() {
    const TOKEN: &str = "queue-test-only";
    let env = Env::new("images-real-withdrawal");
    let (running, _) = real_backend(&env, TOKEN).await;
    let url = format!("ws://{}/", running.addr);
    let web = env.start(&["--server", &url, "--token", TOKEN]).await;
    let mut a = web.channel().await;
    let mut b = web.channel().await;
    let cwd = env.dir.to_string_lossy();
    for page in [&mut a, &mut b] {
        let hello = json!({
            "op":"hello", "id":1, "client":"ref-web-test", "cwd":cwd,
            "version":ref_proto::PROTOCOL_VERSION
        });
        real_rpc(page, hello).await;
    }
    let created = real_rpc(&mut a, json!({"id":2,"op":"create_session","cwd":cwd})).await;
    let sid = created["session"]["id"].as_str().unwrap();
    let session = running.hub.session(sid).unwrap();
    let idle = json!(session.info());
    assert!(idle["id"] == sid && idle["live"] == true && idle["attached"] == 0);
    let busy = Busy::start(&running.hub, &session);
    let mut initial = busy.info(&idle);
    initial["attached"] = 1.into();
    let attach = json!({"id":3,"op":"attach","session_id":sid,"foreground":true});
    let attached = real_rpc(&mut a, attach).await;
    assert!(attached["snapshot"]["info"] == initial);
    assert_eq!(attached["snapshot"]["queued"], json!([]));
    real_rpc(&mut a, json!({"id":4,"op":"detach","session_id":sid})).await;
    let image = ref_proto::ImageData::new("image/gif", STANDARD.encode(GIF));
    let prompt = json!({
        "id":5, "op":"prompt", "session_id":sid, "text":"queued", "images":[image]
    });
    let queued = real_rpc(&mut a, prompt).await;
    assert_eq!(queued["queued"], true);
    let mid = queued["message_id"].as_str().unwrap();
    let image_id = queued_image_id(&session, mid);
    let watch = real_rpc(&mut a, json!({"id":6,"op":"watch_all","enabled":true})).await;
    assert_eq!(watch["sessions"][0]["id"], sid);
    let start = std::time::Instant::now();
    let get = json!({"id":7,"op":"get_image","session_id":sid,"image_id":image_id});
    let result = real_rpc(&mut a, get.clone()).await;
    let bound = Link::from_result(&result, GIF.len());
    let cookie = bound.bind(&web).await;
    let result = real_rpc(&mut a, get).await;
    let unused = Link::from_result(&result, GIF.len());
    assert!(unused.path() == bound.path() && unused.bind != bound.bind);
    let tag = resource_get(unused.get(&web, &cookie), GIF, None).await;
    resource_get(unused.get(&web, &cookie), GIF, Some(&tag)).await;

    let remove = json!({"id":2,"op":"remove_queued","session_id":sid,"message_id":mid});
    let removed = real_rpc(&mut b, remove).await;
    assert!(removed["removed"] == true);
    assert!(restored(&removed, "queued", Some(&image)));
    loop {
        let frame: Value = serde_json::from_str(&a.next_text().await).unwrap();
        let session_event = frame["kind"] == "event" && frame["session_id"] == sid;
        if session_event && frame["event"]["type"] == "queue" {
            assert!(frame["event"]["messages"] == json!([]));
            break;
        }
    }
    revoked(&web, &unused, &cookie, &tag).await;
    assert!(start.elapsed() < STEP_TIMEOUT);
    gap_withdrawal(&web, &mut a, &mut b, &session).await;
    busy.finish(Instant::now() + STEP_TIMEOUT).await;
    drop((a, b));
    running.hub.shutdown.cancel();
    tokio::time::timeout(STEP_TIMEOUT, running.task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn alias_denial_revokes_only_one_image() {
    let env = Env::new("images-alias");
    let (web, listener) = start(&env, &[]).await;
    let mut tab = Tab::open(&web, &listener, false).await;
    let mut peer = Tab::open(&web, &listener, false).await;
    let remote = peer.link(2, STORED, GIF, false).await;
    let remote_cookie = remote.bind(&web).await;
    let other = other_session(&mut tab).await;
    let cookie = other.bind(&web).await;
    let neighbors = [
        other,
        tab.link(3, "message:0:1", GIF, false).await,
        tab.link(4, "message:1:0", GIF, false).await,
        tab.link(5, &markdown(), GIF, false).await,
        tab.link(6, "message:1:2:3", GIF, false).await,
        tab.link(7, "message:g:1", GIF, false).await,
    ];

    for (first_id, second_id, code) in [
        (STORED, "message:00:0", "preview_permission"),
        ("message:00:0", STORED, "preview_unbound"),
        ("message:+0:00", "message:0:+0", ref_proto::ERR_READ_ONLY),
        ("message:01:02:+3", "message:01:2:3", "attachment_missing"),
        (GOAL, "message:g:+0", "attachment_damaged"),
        ("message:g:+0", "message:g:00", "preview_permission"),
        ("message:g:00", GOAL, "preview_unbound"),
    ] {
        let adjacent = if first_id.contains(":g:") {
            STORED
        } else {
            GOAL
        };
        let guard = tab.link(8, adjacent, GIF, false).await;
        let start = std::time::Instant::now();
        let old = tab.link(10, first_id, GIF, false).await;
        let tag = first(old.get(&web, &cookie), GIF).await;
        revalidate(old.get(&web, &cookie), &tag).await;
        tab.ask(12, first_id, false).await;
        tab.ask(11, second_id, false).await;
        tab.reject(11, code, code).await;
        revoked(&web, &old, &cookie, &tag).await;
        tab.answer(12, GIF).await;
        let late = tab.receive().await;
        assert_eq!(late["id"], 12);
        assert_eq!(late["code"], "preview_unbound");
        assert!(late["result"].is_null());

        let fresh = tab.link(13, second_id, GIF, false).await;
        let new_tag = first(fresh.get(&web, &cookie), GIF).await;
        assert!(old.object != fresh.object && tag != new_tag);
        tab.ask(15, second_id, false).await;
        let same = tab.link(14, first_id, GIF, false).await;
        assert!(same.object == fresh.object);
        tab.reject(15, code, "preview_unbound").await;
        deny(fresh.post(&web)).await;
        assert!(same.bind(&web).await == cookie);
        revalidate(same.get(&web, &cookie), &new_tag).await;
        first(guard.get(&web, &cookie), GIF).await;
        assert!(start.elapsed() < STEP_TIMEOUT); // bind must not have expired
    }

    let start = std::time::Instant::now();
    let alias = "message:+0:000";
    let old = tab.link(16, STORED, GIF, false).await;
    let tag = first(old.get(&web, &cookie), GIF).await;
    for code in ["preview_busy", "preview_timeout"] {
        tab.ask(17, alias, false).await;
        tab.reject(17, code, code).await;
        revalidate(old.get(&web, &cookie), &tag).await;
    }
    let mut changed = GIF.to_vec();
    changed[13] = 127;
    let new = tab.link(18, alias, &changed, false).await;
    revoked(&web, &old, &cookie, &tag).await;
    let changed_tag = first(new.get(&web, &cookie), &changed).await;
    assert!(old.object != new.object && changed_tag != tag);
    let retry = tab.link(19, STORED, &changed, true).await;
    revoked(&web, &new, &cookie, &changed_tag).await;
    assert!(new.object != retry.object);
    assert!(first(retry.get(&web, &cookie), &changed).await != changed_tag);
    assert!(start.elapsed() < STEP_TIMEOUT);
    for neighbor in neighbors {
        first(neighbor.get(&web, &cookie), GIF).await;
    }
    first(remote.get(&web, &remote_cookie), GIF).await;
}

#[tokio::test]
async fn missing_attachment_invalidates_only_its_grant() {
    let env = Env::new("images-missing");
    let (web, listener) = start(&env, &[]).await;
    let mut tab = Tab::open(&web, &listener, false).await;
    let other = tab.link(2, "message:1:0", GIF, false).await;
    let cookie = other.bind(&web).await;
    let other_tag = first(other.get(&web, &cookie), GIF).await;
    for (id, code) in [(10, "attachment_missing"), (20, "attachment_damaged")] {
        let old = tab.link(id, STORED, GIF, false).await;
        let tag = first(old.get(&web, &cookie), GIF).await;
        tab.ask(id + 2, STORED, false).await;
        tab.ask(id + 1, STORED, false).await;
        tab.reject(id + 1, code, code).await;
        deny(old.post(&web)).await;
        deny(old.get(&web, &cookie)).await;
        deny(old.get(&web, &cookie).header("If-None-Match", tag.as_str())).await;
        tab.answer(id + 2, GIF).await;
        assert_eq!(tab.receive().await["code"], "preview_unbound");
        revalidate(other.get(&web, &cookie), &other_tag).await;

        tab.ask(id + 3, STORED, false).await;
        let fresh = tab.link(id + 4, STORED, GIF, false).await;
        tab.reject(id + 3, code, "preview_unbound").await;
        assert!(fresh.object != old.object);
        assert!(fresh.bind(&web).await == cookie);
        assert!(first(fresh.get(&web, &cookie), GIF).await != tag);
    }
}

#[tokio::test]
async fn deny_without_broadcast_revokes_old_links() {
    let env = Env::new("images-deny");
    let (web, listener) = start(&env, &[]).await;
    let mut tab = Tab::open(&web, &listener, false).await;
    let image = markdown();
    let neighbor = format!("message:m0:{}", "b".repeat(64));
    let mut link = tab.link(2, &image, GIF, false).await;
    let cookie = link.bind(&web).await;
    let mut tag = first(link.get(&web, &cookie), GIF).await;

    for (id, code) in [
        (10, "preview_permission"),
        (20, "preview_unbound"),
        (30, ref_proto::ERR_READ_ONLY),
    ] {
        let unused = tab.link(id, &image, GIF, false).await;
        assert_eq!(unused.path(), link.path());
        let other = tab.link(id + 1, &neighbor, GIF, false).await;
        let other_tag = first(other.get(&web, &cookie), GIF).await;

        // The later request has the smaller RPC id and is refused first.
        tab.ask(id + 3, &image, false).await;
        tab.ask(id + 2, &image, false).await;
        tab.reject(id + 2, code, code).await;
        deny(link.get(&web, &cookie)).await;
        deny(
            link.get(&web, &cookie)
                .header("If-None-Match", tag.as_str()),
        )
        .await;
        deny(unused.post(&web)).await;
        revalidate(other.get(&web, &cookie), &other_tag).await;
        assert_eq!(other.bind(&web).await, cookie);

        tab.answer(id + 3, GIF).await;
        let late = tab.receive().await;
        assert_eq!(late["id"], id + 3);
        assert_eq!(late["ok"], false);
        assert_eq!(late["code"], "preview_unbound");
        assert!(late["result"].is_null());
        deny(
            link.get(&web, &cookie)
                .header("If-None-Match", tag.as_str()),
        )
        .await;

        let fresh = tab.link(id + 4, &image, GIF, false).await;
        assert_ne!(fresh.path(), link.path());
        let req = fresh
            .get(&web, &cookie)
            .header("If-None-Match", tag.as_str());
        let fresh_tag = first(req, GIF).await;
        assert_ne!(fresh_tag, tag);
        link = fresh;
        tag = fresh_tag;
    }

    // The newer success commits first. Only the pre-refusal code is retired.
    tab.ask(41, &image, false).await;
    let newer = tab.link(40, &image, GIF, false).await;
    assert_eq!(newer.path(), link.path());
    tab.reject(41, "preview_permission", "preview_unbound")
        .await;
    deny(link.post(&web)).await;
    assert_eq!(first(newer.get(&web, &cookie), GIF).await, tag);
    revalidate(newer.get(&web, &cookie), &tag).await;
    assert_eq!(newer.bind(&web).await, cookie);

    for (id, code) in [(42, "preview_busy"), (43, "preview_timeout")] {
        tab.ask(id, &image, false).await;
        tab.reject(id, code, code).await;
        revalidate(newer.get(&web, &cookie), &tag).await;
    }
}

#[tokio::test]
async fn origin_and_tls() {
    for tls in [false, true] {
        let env = Env::new("images-origin");
        let mut options = vec!["--host", "0.0.0.0"];
        if !tls {
            options.push("--no-tls");
        }
        let (web, listener) = start(&env, &options).await;
        assert_eq!(web.tls, tls);
        let mut tab = Tab::open(&web, &listener, false).await;
        let link = tab.link(2, GOAL, GIF, false).await;
        let bind = link.binding(&web);
        let body = json!({"bind":link.bind});
        let scheme = if tls { "https" } else { "http" };
        let wrong_port = format!("{scheme}://{LOOPBACK}:1");
        let post = || web.http.post(&bind).header("Origin", web.origin());
        deny(web.http.post(&bind).json(&body)).await;
        deny(
            web.http
                .post(&bind)
                .header("Origin", "null")
                .header("Sec-Fetch-Site", "same-origin")
                .json(&body),
        )
        .await;
        deny(
            web.http
                .post(&bind)
                .header("Origin", wrong_port.as_str())
                .json(&body),
        )
        .await;
        let spoof = if tls { "http" } else { "https" };
        deny(
            web.http
                .post(&bind)
                .header("Origin", format!("{spoof}://{LOOPBACK}:{}", web.port))
                .header("X-Forwarded-Proto", spoof)
                .json(&body),
        )
        .await;
        deny(post().body(body.to_string())).await;
        deny(post().json(&json!([link.bind]))).await;
        let duplicate = format!(r#"{{"bind":"{0}","bind":"{0}"}}"#, link.bind);
        deny(
            post()
                .header("Content-Type", "application/json")
                .body(duplicate),
        )
        .await;
        deny(post().json(&json!({"bind":link.bind,"extra":0}))).await;
        deny(
            post()
                .header("Content-Type", "application/json")
                .body(format!("{body}{}", " ".repeat(256))),
        )
        .await;
        deny(
            web.http
                .post(format!("{bind}?x=y"))
                .header("Origin", web.origin())
                .json(&body),
        )
        .await;
        deny(web.http.get(&bind)).await;
        let pair = link.bind(&web).await;
        let cookie = pair.as_str();
        let next = tab.link(3, STORED, GIF, false).await;
        let (a, b) = tokio::join!(next.post(&web).send(), next.post(&web).send());
        let statuses = (a.unwrap().status().as_u16(), b.unwrap().status().as_u16());
        assert!(matches!(statuses, (204, 404) | (404, 204)));
        let get = || link.get(&web, cookie).header("If-None-Match", "*");
        let url = web.url(&link.path());
        for (header, value) in [
            ("Origin", "https://example.invalid"),
            ("Origin", &wrong_port),
            ("Host", "127.0.0.1:1"),
            ("Host", &format!("localhost:{}", web.port)),
            ("Range", "bytes=0-1"),
            ("Sec-Fetch-Site", "cross-site"),
            ("Sec-Fetch-Site", "same-site"),
            ("Sec-Fetch-Dest", "document"),
            ("Sec-Fetch-Mode", "navigate"),
        ] {
            deny(get().header(header, value)).await;
        }
        deny(web.http.get(format!("{url}?x=1")).header("Cookie", cookie)).await;
        deny(web.http.head(&url).header("Cookie", cookie)).await;
        deny(web.http.post(&url).header("Cookie", cookie)).await;
        deny(web.http.get(format!("{url}/")).header("Cookie", cookie)).await;
        let encoded = format!("%{:02X}{}", link.object.as_bytes()[0], &link.object[1..]);
        deny(
            web.http
                .get(url.replace(&link.object, &encoded))
                .header("Cookie", cookie),
        )
        .await;
        let valid = link
            .get(&web, cookie)
            .header("Origin", web.origin())
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Dest", "image");
        first(valid, GIF).await;
        let log = web.stderr() + &web.stdout();
        for secret in [
            &link.scope,
            &link.object,
            &link.bind,
            &pair,
            &STANDARD.encode(GIF),
        ] {
            assert!(!log.contains(secret));
        }
    }
}
