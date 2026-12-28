//! Browser-like sealed control channel, private upstream, real ref-web HTTP listener.

mod common;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use common::*;
use futures_util::SinkExt as _;
use reqwest::{RequestBuilder, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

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
        let frame = self.receive().await;
        assert_eq!(frame["id"], id);
        assert_eq!(frame["ok"], true);
        let link: Link = serde_json::from_value(frame["result"]["image"].clone()).unwrap();
        for hex in [&link.scope, &link.object, &link.bind] {
            assert_eq!(hex.len(), 64);
            assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        }
        assert_eq!(link.mime, "image/gif");
        assert_eq!(link.size, bytes.len());
        assert!((1..=30_000).contains(&link.ttl_ms));
        link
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
        let response = self.post(web).send().await.unwrap();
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
        assert_ne!(value, self.bind);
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
    let response = req.send().await.unwrap();
    assert_eq!(response.status(), 404);
    let headers = response.headers();
    assert_eq!(headers["cache-control"], "no-store");
    for forbidden in ["etag", "set-cookie", "location", "access-control-allow-origin"] {
        assert!(!headers.contains_key(forbidden));
    }
    assert!(response.bytes().await.unwrap().is_empty());
}

fn cache_headers(response: &Response) -> String {
    let headers = response.headers();
    assert_eq!(headers["cache-control"], "private, no-cache, must-revalidate");
    assert_eq!(headers["vary"], "Cookie");
    assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(!headers.contains_key("access-control-allow-origin"));
    let tag = headers["etag"].to_str().unwrap();
    assert!(tag.starts_with('"') && tag.ends_with('"'));
    tag.to_owned()
}

async fn first(req: RequestBuilder, bytes: &[u8]) -> String {
    let response = req.send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "image/gif");
    assert_eq!(response.content_length(), Some(bytes.len() as u64));
    let tag = cache_headers(&response);
    assert_eq!(response.bytes().await.unwrap().as_ref(), bytes);
    tag
}

async fn revalidate(req: RequestBuilder, tag: &str) {
    let response = req.header("If-None-Match", tag).send().await.unwrap();
    assert_eq!(response.status(), 304);
    assert_eq!(cache_headers(&response), tag);
    assert!(response.bytes().await.unwrap().is_empty());
}

const MAX_MESSAGE: usize = 128 << 20;
static LARGE_CASE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shutdown_during_blocked_upstream_write() {
    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpSocket;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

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
        assert_eq!(probe.unwrap_err().kind(), std::io::ErrorKind::ConnectionRefused);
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
    let mut socket = tokio::net::TcpStream::connect((LOOPBACK, web.port)).await.unwrap();
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {LOOPBACK}:{}\r\nCookie: {cookie}\r\n\r\n",
        link.path(), web.port
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut status = [0; 12];
    tokio::time::timeout(STEP_TIMEOUT, socket.read_exact(&mut status)).await.unwrap().unwrap();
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
    tab.request(json!({"id":5,"op":"undo","session_id":"t"})).await;
    let prefix = r#"{"kind":"response","id":5,"ok":true,"result":{"images":[{"data":""#;
    unchanged(&mut tab, sized(prefix, "\"}]}}", history), true).await;

    let data = STANDARD.encode(GIF);
    let response = format!(
        r#"{{"result":{{"im\u0061ge":{{"mime":"image/gif","data":"{data}"}}}},"ok":true,"kind":"response","id":3}}"#
    );
    let padded = format!("{}{response}", " ".repeat(70 << 10));
    tab.backend.send(Message::binary(padded.into_bytes())).await.unwrap();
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
    tab.backend.get_mut().write_all(&[1, 1, 0xe2, 0x89, 0, 0x80, 2, 0x82, 0xac]).await.unwrap();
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
    metadata.send(json!({"kind":"event","session_id":"s".repeat(1025)})).await;
    assert_eq!(metadata.page.next_close().await.0, 4413);
    healthy.link(2, STORED, GIF, false).await;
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
        assert_eq!(cookie.get_or_insert(bound.clone()), &bound);
        deny(link.post(&web)).await;
        let tag = first(link.get(&web, &bound), GIF).await;
        revalidate(link.get(&web, &bound), &tag).await;
        let same = tab.link(id + 1, image, GIF, false).await;
        assert_eq!(same.path(), link.path());
        assert_ne!(same.bind, link.bind);
        revalidate(same.get(&web, &bound), &tag).await;
        id += 2;
    }
    let cookie = cookie.unwrap();
    let original = tab.link(id, &markdown(), GIF, false).await;
    let tag = first(original.get(&web, &cookie), GIF).await;
    let mut changed = GIF.to_vec();
    changed[13] = 127; // same length, different colour table
    let new = tab.link(id + 1, &markdown(), &changed, false).await;
    assert_ne!(original.path(), new.path());
    deny(original.get(&web, &cookie).header("If-None-Match", tag.as_str())).await;
    let req = new.get(&web, &cookie).header("If-None-Match", tag.as_str());
    assert_ne!(first(req, &changed).await, tag);
    let retry = tab.link(id + 2, &markdown(), &changed, true).await;
    assert_ne!(retry.path(), new.path());
    deny(new.get(&web, &cookie)).await;
    assert_eq!(retry.bind(&web).await, cookie);
    deny(new.post(&web)).await;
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
    for invalid in [
        &cb,
        &format!("{ca}; {ca}"),
        &format!("{ca}; {cb}"),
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
    tab.send(json!({"kind":"config_changed","warnings":[]})).await;
    assert_eq!(tab.receive().await["kind"], "config_changed");
    deny(link.get(&web, &cookie).header("If-None-Match", tag.as_str())).await;
    tab.answer(3, GIF).await;
    let late = tab.receive().await;
    assert_eq!(late["id"], 3);
    assert_eq!(late["code"], "preview_unbound");
    assert!(late["result"]["image"].is_null());
    tab.ask(4, &markdown(), false).await;
    tab.reject(4, "preview_permission", "preview_permission").await;
    let replaced = tab.link(5, &markdown(), GIF, false).await;
    assert_ne!(replaced.path(), link.path());
    let tag = first(replaced.get(&web, &cookie), GIF).await;
    tab.send(json!({
        "kind":"event", "session_id":"session",
        "event":{"type":"removed","message_id":"message"}
    }))
    .await;
    assert_eq!(tab.receive().await["event"]["type"], "removed");
    deny(replaced.get(&web, &cookie).header("If-None-Match", tag.as_str())).await;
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
    let ack = |id: u64| json!({
        "kind":"response", "id":id, "ok":true, "result":{"sessions":sessions}
    });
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
}

async fn real_rpc(page: &mut Channel, request: Value) -> Value {
    let data = serde_json::to_vec(&request).unwrap();
    let wire = page.seal(channel::Kind::Text, &data);
    page.ws.send(Message::binary(wire)).await.unwrap();
    loop {
        let frame: Value = serde_json::from_str(&page.next_text().await).unwrap();
        if frame["kind"] == "response" && frame["id"] == request["id"] {
            assert_eq!(frame["ok"], true);
            return frame["result"].clone();
        }
    }
}

#[tokio::test]
async fn real_cross_tab_queue_withdrawal() {
    use ref_server::session::{RunHandle, Session};

    // Do not leave a synthetic run behind, even on an assertion failure.
    struct Busy(std::sync::Arc<Session>, bool);
    impl Drop for Busy {
        fn drop(&mut self) {
            let mut state = self.0.lock();
            state.run = None;
            state.title_started = self.1;
        }
    }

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
    let busy = {
        let mut state = session.lock();
        assert!(state.run.is_none());
        let guard = Busy(session.clone(), state.title_started);
        state.title_started = true;
        state.run = Some(RunHandle {
            cancel: tokio_util::sync::CancellationToken::new(),
            retry_now: std::sync::Arc::new(tokio::sync::Notify::new()),
            id: 1,
        });
        guard
    };
    let attach = json!({"id":3,"op":"attach","session_id":sid,"foreground":true});
    let attached = real_rpc(&mut a, attach).await;
    assert_eq!(attached["snapshot"]["queued"], json!([]));
    real_rpc(&mut a, json!({"id":4,"op":"detach","session_id":sid})).await;
    let prompt = json!({
        "id":5, "op":"prompt", "session_id":sid, "text":"queued",
        "images":[ref_proto::ImageData::new("image/gif", STANDARD.encode(GIF))]
    });
    let queued = real_rpc(&mut a, prompt).await;
    assert_eq!(queued["queued"], true);
    let mid = queued["message_id"].as_str().unwrap();
    // The backend can resize the submitted image.
    let (image_id, image) = {
        let state = session.lock();
        let message = state.queue.front().unwrap();
        assert_eq!(message.id, mid);
        let part = message
            .parts
            .iter()
            .position(|p| matches!(p, ref_proto::Part::Image { .. }));
        let id = ref_proto::image_id(mid, part.unwrap(), 0);
        let image = message.image(&id).unwrap().clone();
        (id, image)
    };
    let watch = real_rpc(&mut a, json!({"id":6,"op":"watch_all","enabled":true})).await;
    assert_eq!(watch["sessions"][0]["id"], sid);
    let start = std::time::Instant::now();
    let get = json!({"id":7,"op":"get_image","session_id":sid,"image_id":image_id});
    let result = real_rpc(&mut a, get.clone()).await;
    let bound: Link = serde_json::from_value(result["image"].clone()).unwrap();
    let cookie = bound.bind(&web).await;
    let result = real_rpc(&mut a, get).await;
    let unused: Link = serde_json::from_value(result["image"].clone()).unwrap();
    assert!(unused.object == bound.object && unused.bind != bound.bind);
    let response = unused.get(&web, &cookie).send().await.unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let tag = cache_headers(&response);
    assert!(STANDARD.encode(response.bytes().await.unwrap()) == image.data);
    revalidate(unused.get(&web, &cookie), &tag).await;

    let remove = json!({"id":2,"op":"remove_queued","session_id":sid,"message_id":mid});
    let restored = real_rpc(&mut b, remove).await;
    assert_eq!(restored["removed"], true);
    assert!(restored["images"][0]["data"] == image.data);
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
    drop(busy);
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
        let adjacent = if first_id.contains(":g:") { STORED } else { GOAL };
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
        deny(link.get(&web, &cookie).header("If-None-Match", tag.as_str())).await;
        deny(unused.post(&web)).await;
        revalidate(other.get(&web, &cookie), &other_tag).await;
        assert_eq!(other.bind(&web).await, cookie);

        tab.answer(id + 3, GIF).await;
        let late = tab.receive().await;
        assert_eq!(late["id"], id + 3);
        assert_eq!(late["ok"], false);
        assert_eq!(late["code"], "preview_unbound");
        assert!(late["result"].is_null());
        deny(link.get(&web, &cookie).header("If-None-Match", tag.as_str())).await;

        let fresh = tab.link(id + 4, &image, GIF, false).await;
        assert_ne!(fresh.path(), link.path());
        let req = fresh.get(&web, &cookie).header("If-None-Match", tag.as_str());
        let fresh_tag = first(req, GIF).await;
        assert_ne!(fresh_tag, tag);
        link = fresh;
        tag = fresh_tag;
    }

    // The newer success commits first. Only the pre-refusal code is retired.
    tab.ask(41, &image, false).await;
    let newer = tab.link(40, &image, GIF, false).await;
    assert_eq!(newer.path(), link.path());
    tab.reject(41, "preview_permission", "preview_unbound").await;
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
        deny(post().header("Content-Type", "application/json").body(duplicate)).await;
        deny(post().json(&json!({"bind":link.bind,"extra":0}))).await;
        deny(
            post().header("Content-Type", "application/json")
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
