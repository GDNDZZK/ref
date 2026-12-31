//! The key handshake and the sealed frames on `/ws`, seen from a browser's side.

mod common;

use std::time::{Duration, Instant};

use common::channel::{Kind, MAC_LEN};
use common::*;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

const BACKEND_TOKEN: &str = "backend-secret";
const WRONG_KEY: &str = "this is not the key at all";
/// The pause before a wrong key is answered is one second.
const AT_LEAST_THE_PAUSE: Duration = Duration::from_millis(900);
/// Time for a wrongly connected backend to show up, if it was going to.
const SETTLE: Duration = Duration::from_millis(400);
/// More than a handshake message may hold (1 KiB).
const TOO_LONG: usize = 2000;
const MAX_HANDSHAKES: usize = 16;
/// The handshake timeout is 10 seconds.
const PAST_THE_TIMEOUT: Duration = Duration::from_secs(15);
const BAD_MESSAGE: u16 = 4400;
const KEY_REJECTED: u16 = 4401;
const HANDSHAKE_TIMEOUT: u16 = 4408;
const BAD_FRAME_REASON: &str = "bad frame";

async fn web_with_fake_upstream(env: &Env) -> (Web, FakeUpstream) {
    let upstream = fake_upstream().await;
    let server = format!("ws://{LOOPBACK}:{}/", upstream.port);
    let web = env
        .start(&["--server", &server, "--token", BACKEND_TOKEN])
        .await;
    (web, upstream)
}

fn backend_was_contacted(upstream: &FakeUpstream) -> bool {
    upstream.handshake_query.borrow().is_some()
}

#[tokio::test]
async fn a_wrong_key_is_refused_after_a_pause_and_never_reaches_the_backend() {
    let env = Env::new("wrong-key");
    let (web, upstream) = web_with_fake_upstream(&env).await;
    let started = Instant::now();
    let closed = Channel::sign_in(web.ws().await, WRONG_KEY).await.err();
    assert_eq!(closed, Some((KEY_REJECTED, "key rejected".to_string())));
    assert!(
        started.elapsed() >= AT_LEAST_THE_PAUSE,
        "{:?}",
        started.elapsed()
    );
    tokio::time::sleep(SETTLE).await;
    assert!(!backend_was_contacted(&upstream));
}

#[tokio::test]
async fn nothing_reaches_the_backend_before_the_handshake_ends() {
    let env = Env::new("no-auth");
    let (web, upstream) = web_with_fake_upstream(&env).await;
    let mut ws = web.ws().await;
    let hello = next_text(&mut ws).await;
    assert!(channel::parse_hello(&hello).is_some(), "{hello}");
    tokio::time::sleep(SETTLE).await;
    assert!(!backend_was_contacted(&upstream), "connected without a key");

    let (root, sn, cn) = (
        channel::Root::derive(web.key.as_bytes(), &channel::parse_hello(&hello).unwrap().0),
        channel::parse_hello(&hello).unwrap().1,
        [7; channel::NONCE_LEN],
    );
    let auth = channel::auth_json(&cn, &root.auth_mac(&sn, &cn));
    ws.send(Message::text(auth)).await.unwrap();
    let (mut sealer, mut opener) = root.client_channel(&sn, &cn);
    // Frame 0 arrives before any backend connection is made.
    let frame_zero = match next_message(&mut ws).await {
        Message::Binary(wire) => {
            let (kind, plain) = opener.open(&wire).unwrap();
            assert_eq!(kind, Kind::Text);
            serde_json::from_slice::<serde_json::Value>(&plain).unwrap()
        }
        other => panic!("expected frame 0, got {other:?}"),
    };
    tokio::time::sleep(SETTLE).await;
    assert!(
        !backend_was_contacted(&upstream),
        "connected before connect_upstream"
    );

    let connect_cmd = sealer.seal(
        Kind::Binary,
        br#"{"op":"connect_upstream","mode":"cli_default"}"#,
    );
    ws.send(Message::Binary(connect_cmd.into())).await.unwrap();
    match next_message(&mut ws).await {
        Message::Binary(wire) => {
            let (kind, plain) = opener.open(&wire).unwrap();
            assert_eq!(kind, Kind::Binary);
            let reply: serde_json::Value = serde_json::from_slice(&plain).unwrap();
            assert_eq!(reply["op"], "upstream_ready");
            assert_eq!(reply["cwd"], frame_zero["cwd"]);
        }
        other => panic!("expected upstream_ready, got {other:?}"),
    }
    assert!(backend_was_contacted(&upstream));
}

#[tokio::test]
async fn malformed_control_frames_close_with_4400_before_upstream() {
    let env = Env::new("bad-ctrl");
    let (web, upstream) = web_with_fake_upstream(&env).await;

    let mut text_before_ctrl = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    text_before_ctrl.send_text(r#"{"id":1,"op":"hello"}"#).await;
    assert_eq!(
        text_before_ctrl.next_close().await,
        (BAD_MESSAGE, BAD_FRAME_REASON.to_string())
    );

    let mut invalid_json = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    invalid_json.send_binary(b"not-json").await;
    assert_eq!(
        invalid_json.next_close().await,
        (BAD_MESSAGE, BAD_FRAME_REASON.to_string())
    );

    let mut unknown_op = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    unknown_op.send_binary(br#"{"op":"unknown"}"#).await;
    assert_eq!(
        unknown_op.next_close().await,
        (BAD_MESSAGE, BAD_FRAME_REASON.to_string())
    );

    tokio::time::sleep(SETTLE).await;
    assert!(!backend_was_contacted(&upstream));
}
#[tokio::test]
async fn a_recorded_auth_does_not_work_on_a_new_connection() {
    let env = Env::new("replay");
    let (web, _upstream) = web_with_fake_upstream(&env).await;

    // The first connection signs in; an eavesdropper records its auth message.
    let mut first = web.ws().await;
    let (root, sn, cn) = Channel::start_handshake(&mut first, &web.key).await;
    let recorded = channel::auth_json(&cn, &root.auth_mac(&sn, &cn));
    first.send(Message::text(recorded.clone())).await.unwrap();
    assert!(matches!(next_message(&mut first).await, Message::Binary(_)));

    // A new connection has a new server nonce, so the same message fails.
    let mut second = web.ws().await;
    let hello = next_text(&mut second).await;
    assert_ne!(channel::parse_hello(&hello).unwrap().1, sn);
    second.send(Message::text(recorded)).await.unwrap();
    match next_message(&mut second).await {
        Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), KEY_REJECTED),
        other => panic!("expected a close, got {other:?}"),
    }
}

#[tokio::test]
async fn frames_that_were_changed_repeated_or_reordered_close_the_tunnel() {
    let env = Env::new("tamper");
    let (web, _upstream) = web_with_fake_upstream(&env).await;
    let bad_frame = (BAD_MESSAGE, BAD_FRAME_REASON.to_string());

    let mut changed = web.channel().await;
    let mut wire = changed.seal(Kind::Text, b"changed");
    wire[0] ^= 1;
    changed.send_wire(wire).await;
    assert_eq!(changed.next_close().await, bad_frame);

    let mut repeated = web.channel().await;
    let wire = repeated.seal(Kind::Text, b"once");
    repeated.send_wire(wire.clone()).await;
    assert_eq!(repeated.next_text().await, "once");
    repeated.send_wire(wire).await;
    assert_eq!(repeated.next_close().await, bad_frame);

    let mut reordered = web.channel().await;
    let first = reordered.seal(Kind::Text, b"first");
    let second = reordered.seal(Kind::Text, b"second");
    reordered.send_wire(second).await;
    assert_eq!(reordered.next_close().await, bad_frame);
    drop(first);

    let mut truncated = web.channel().await;
    let wire = truncated.seal(Kind::Text, b"cut");
    truncated.send_wire(wire[..wire.len() - 1].to_vec()).await;
    assert_eq!(truncated.next_close().await, bad_frame);

    let mut plain = web.channel().await;
    plain.ws.send(Message::text("not sealed")).await.unwrap();
    assert_eq!(plain.next_close().await, bad_frame);

    // A frame sealed under another key does not open.
    let mut wrong_key = web.channel().await;
    let mut other = common::channel::Root::derive(WRONG_KEY.as_bytes(), &[0; 16])
        .client_channel(&[0; 16], &[0; 16])
        .0;
    wrong_key.send_wire(other.seal(Kind::Text, b"x")).await;
    assert_eq!(wrong_key.next_close().await, bad_frame);
}

#[tokio::test]
async fn text_and_binary_frames_keep_their_kind() {
    let env = Env::new("kinds");
    let (web, _upstream) = web_with_fake_upstream(&env).await;
    let mut tab = web.channel().await;
    tab.send_text("text").await;
    tab.send_binary(b"binary").await;
    tab.send_text("").await;
    assert_eq!(tab.next_event().await, Event::Text("text".into()));
    assert_eq!(tab.next_event().await, Event::Binary(b"binary".to_vec()));
    assert_eq!(tab.next_event().await, Event::Text(String::new()));
}

#[tokio::test]
async fn malformed_handshake_messages_close_with_4400() {
    let env = Env::new("bad-hs");
    let (web, upstream) = web_with_fake_upstream(&env).await;
    let valid_cn = "00".repeat(channel::NONCE_LEN);
    let short_mac = "00".repeat(MAC_LEN - 1);
    let attempts = [
        Message::text("not json"),
        Message::text(r#"{"t":"auth"}"#),
        Message::text(format!(r#"{{"t":"auth","cn":"00","mac":"{short_mac}"}}"#)),
        Message::text(format!(r#"{{"t":"hi","cn":"{valid_cn}","mac":"00"}}"#)),
        Message::text("x".repeat(TOO_LONG)),
        Message::binary(vec![1, 2, 3]),
    ];
    for attempt in attempts {
        let mut ws = web.ws().await;
        let _hello = next_text(&mut ws).await;
        ws.send(attempt.clone()).await.unwrap();
        match next_message(&mut ws).await {
            Message::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), BAD_MESSAGE, "{attempt:?}");
            }
            other => panic!("expected a close for {attempt:?}, got {other:?}"),
        }
    }
    // A well-formed message with a wrong MAC is a rejected key, not a malformed one.
    let mut ws = web.ws().await;
    let _hello = next_text(&mut ws).await;
    let wrong_mac = "11".repeat(MAC_LEN);
    ws.send(Message::text(format!(
        r#"{{"t":"auth","cn":"{valid_cn}","mac":"{wrong_mac}"}}"#
    )))
    .await
    .unwrap();
    match next_message(&mut ws).await {
        Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), KEY_REJECTED),
        other => panic!("expected a close, got {other:?}"),
    }
    assert!(!backend_was_contacted(&upstream));
}

#[tokio::test]
async fn a_connection_that_never_answers_the_hello_times_out() {
    let env = Env::new("hs-timeout");
    let (web, upstream) = web_with_fake_upstream(&env).await;
    let mut ws = web.ws().await;
    let _hello = next_text(&mut ws).await;
    let closed = tokio::time::timeout(PAST_THE_TIMEOUT, ws.next()).await;
    match closed.expect("the server never gave up").unwrap().unwrap() {
        Message::Close(Some(frame)) => {
            assert_eq!(u16::from(frame.code), HANDSHAKE_TIMEOUT);
            assert_eq!(frame.reason.as_str(), "handshake timed out");
        }
        other => panic!("expected a close, got {other:?}"),
    }
    assert!(!backend_was_contacted(&upstream));
}

#[tokio::test]
async fn only_sixteen_handshakes_run_at_once() {
    let env = Env::new("hs-limit");
    let (web, _upstream) = web_with_fake_upstream(&env).await;
    let mut waiting = Vec::new();
    for _ in 0..MAX_HANDSHAKES {
        waiting.push(web.ws().await);
    }
    let refused = web.try_ws(Some(web.origin()), None).await.err().unwrap();
    match refused {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            assert_eq!(response.status().as_u16(), 503);
        }
        other => panic!("expected an HTTP rejection, got {other:?}"),
    }
    // Slots free up when handshakes end, and a signed-in tab does not hold one.
    drop(waiting);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut tab = loop {
        match web.try_ws(Some(web.origin()), None).await {
            Ok(ws) => break ws,
            Err(_) if Instant::now() < deadline => tokio::time::sleep(POLL_FAST).await,
            Err(e) => panic!("no slot came free: {e}"),
        }
    };
    let _ = next_text(&mut tab).await;
    drop(tab);
    let mut signed_in = Vec::new();
    for _ in 0..MAX_HANDSHAKES {
        signed_in.push(web.channel().await);
    }
    assert_eq!(signed_in.len(), MAX_HANDSHAKES);
}

#[tokio::test]
async fn active_slots_are_separate_from_handshakes() {
    let env = Env::new("active-limit");
    let listener = tokio::net::TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let web = env.start(&["--server", &url]).await;
    let open = || async {
        let accept = async {
            let tcp = listener.accept().await.unwrap().0;
            tokio_tungstenite::accept_async(tcp).await.unwrap()
        };
        tokio::join!(web.channel(), accept)
    };
    let mut live = Vec::new();
    for _ in 0..16 {
        live.push(open().await);
    }
    let mut extra = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    assert_eq!(extra.info["channel_control"], true);
    assert_eq!(extra.next_close().await, (4429, "bridge busy".into()));
    assert!(
        tokio::time::timeout(SETTLE, listener.accept())
            .await
            .is_err()
    );
    // Even an incomplete upstream frame while a real RPC id is outstanding
    // must not prevent a tab close from releasing its active slot.
    let (mut tab, mut old) = live.pop().unwrap();
    tab.send_text(r#"{"op":"get_config","id":7}"#).await;
    assert!(old.next().await.unwrap().unwrap().is_text());
    old.get_mut()
        .write_all(&[0x81, 126, 1, 0, b'{'])
        .await
        .unwrap();
    tokio::time::sleep(POLL_FAST).await;
    drop(tab);
    let closed = tokio::time::timeout(STEP_TIMEOUT, old.next())
        .await
        .unwrap();
    assert!(matches!(closed, Some(Ok(Message::Close(_)))));
    let _replacement = tokio::time::timeout(STEP_TIMEOUT, open()).await.unwrap();
}

const ACTIVE: usize = 16;
const OBSERVER: &str = "private-observer-test-key";
const CONNECT: &[u8] = br#"{"op":"connect_upstream","mode":"cli_default"}"#;
const PING: Duration = Duration::from_secs(30);
const SILENCE: Duration = Duration::from_secs(60);
const SLACK: Duration = Duration::from_secs(3);
const WINDOW: u32 = 16 << 10;
const PAYLOAD: usize = 8 << 20;
const BUSY: u16 = 4429;
const BACKEND_LOST: u16 = 1011;
const LIMIT: u16 = 4413;

fn elapsed_near(start: Instant, expected: Duration) {
    let elapsed = start.elapsed();
    assert!(
        elapsed.abs_diff(expected) <= SLACK,
        "{elapsed:?} vs {expected:?}"
    );
}

async fn send_checked(page: &mut Channel, kind: Kind, data: &[u8]) {
    let wire = page.seal(kind, data);
    timeout(STEP_TIMEOUT, page.ws.send(Message::binary(wire)))
        .await
        .unwrap()
        .unwrap();
}

async fn listener() -> TcpListener {
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(WINDOW).unwrap();
    socket
        .bind((std::net::Ipv4Addr::LOCALHOST, 0).into())
        .unwrap();
    socket.listen(64).unwrap()
}

async fn controlled_web(env: &Env, listener: &TcpListener) -> Web {
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    env.start(&[
        "--server",
        &url,
        "--token",
        BACKEND_TOKEN,
        "--observer-token",
        "private-observer-token",
        "--observer-key",
        OBSERVER,
    ])
    .await
}

#[cfg(windows)]
fn narrow_connected(tcp: &TcpStream) {
    use std::os::windows::io::AsSocket;

    let handle = tcp.as_socket().try_clone_to_owned().unwrap();
    let socket = TcpSocket::from_std_stream(handle.into());
    socket.set_recv_buffer_size(WINDOW).unwrap();
    assert!(socket.recv_buffer_size().unwrap() <= WINDOW);
}

async fn narrow_ws(web: &Web) -> Ws {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(WINDOW).unwrap();
    let tcp = socket
        .connect((std::net::Ipv4Addr::LOCALHOST, web.port).into())
        .await
        .unwrap();
    #[cfg(windows)]
    narrow_connected(&tcp);
    let url = format!("ws://{LOOPBACK}:{}/ws", web.port);
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("origin", web.origin().parse().unwrap());
    tokio_tungstenite::client_async(request, TestStream::Plain(tcp))
        .await
        .unwrap()
        .0
}

struct Pair {
    page: Channel,
    peer: Ws,
    ready: Instant,
    #[cfg(target_os = "linux")]
    phase: PagePhase,
}

#[cfg(target_os = "linux")]
struct PagePhase {
    base: Instant,
    seen: u32,
    last: Option<Instant>,
    flushing: bool,
    armed: bool,
}

#[cfg(target_os = "linux")]
impl PagePhase {
    // The pump cannot start before the upstream handshake. A delayed Ping
    // must never buy another full period measured from its receipt.
    fn guard(&self) -> Instant {
        self.base + PING * (self.seen + 1) - SLACK
    }

    fn check_gap(&self) {
        if self.armed {
            assert!(!self.flushing, "fixture has an unflushed page Pong");
            assert!(Instant::now() < self.guard(), "fixture missed page gap");
        }
    }

    fn check_tick(&self, ready: Instant, at: Instant, tick: Duration) {
        assert!(
            at >= self.base + tick - SLACK && at.duration_since(ready).abs_diff(tick) <= SLACK,
            "fixture page Ping out of phase"
        );
    }

    async fn tick(&mut self, ws: &mut Ws, ready: Instant) {
        let tick = PING * (self.seen + 1);
        let until = ready + tick + SLACK;
        if !self.flushing {
            assert!(Instant::now() <= until, "fixture page Ping overdue");
            let frame = tokio::time::timeout_at(until.into(), ws.next()).await;
            let at = Instant::now();
            let Ok(Some(Ok(Message::Ping(data)))) = frame else {
                panic!("fixture missing page Ping");
            };
            assert!(data.is_empty(), "fixture expected empty page Ping");
            self.check_tick(ready, at, tick);
            self.last = Some(at);
            self.flushing = true;
        }

        // select! can drop the reader here. Resume the same automatic Pong
        // with the original deadline before reading or counting another Ping.
        let flush_by = until.min(self.last.unwrap() + STEP_TIMEOUT);
        assert!(Instant::now() <= flush_by, "fixture page Pong overdue");
        let flushed = tokio::time::timeout_at(flush_by.into(), ws.flush())
            .await
            .expect("fixture page Pong timed out");
        assert!(flushed.is_ok(), "fixture page Pong failed");
        assert!(Instant::now() <= flush_by, "fixture page Pong overdue");
        self.seen += 1;
        self.flushing = false;
    }
}

impl Pair {
    async fn open(web: &Web, listener: &TcpListener, key: &str) -> Self {
        let mut page = Channel::sign_in_only(narrow_ws(web).await, key)
            .await
            .unwrap();
        assert_eq!(page.info["readonly"] == true, key == OBSERVER);
        send_checked(&mut page, Kind::Binary, CONNECT).await;
        let peer = timeout(STEP_TIMEOUT, async {
            let tcp = listener.accept().await.unwrap().0;
            #[cfg(windows)]
            narrow_connected(&tcp);
            #[cfg(target_os = "linux")]
            let base = Instant::now();
            let peer = tokio_tungstenite::accept_async(TestStream::Plain(tcp))
                .await
                .unwrap();
            #[cfg(target_os = "linux")]
            {
                (peer, base)
            }
            #[cfg(not(target_os = "linux"))]
            {
                peer
            }
        })
        .await
        .unwrap();
        #[cfg(target_os = "linux")]
        let (peer, base) = peer;
        let Event::Binary(bytes) = page.next_event().await else {
            panic!("missing ready");
        };
        let ready: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(ready["op"], "upstream_ready");
        Self {
            page,
            peer,
            ready: Instant::now(),
            #[cfg(target_os = "linux")]
            phase: PagePhase {
                base,
                seen: 0,
                last: None,
                flushing: false,
                armed: false,
            },
        }
    }

    #[cfg(target_os = "linux")]
    fn arm_ticks(&mut self) {
        let phase = &mut self.phase;
        assert!(!phase.armed, "fixture page already armed");
        assert!(
            (phase.base..=phase.base + SLACK).contains(&self.ready),
            "fixture late page readiness"
        );
        phase.armed = true;
        phase.check_gap();
    }

    #[cfg(target_os = "linux")]
    async fn finish_ticks(&mut self, expected: u32) {
        assert!(self.phase.armed, "fixture page not armed");
        if self.phase.seen >= expected {
            // Already complete: check the receipt, not the age of this handoff.
            self.phase_limit(expected);
            return;
        }
        let until = (Instant::now() + STEP_TIMEOUT).min(self.ready + PING * expected + SLACK);
        tokio::time::timeout_at(until.into(), async {
            while self.phase.seen < expected {
                self.phase.tick(&mut self.page.ws, self.ready).await;
            }
        })
        .await
        .expect("fixture page ticks timed out");
        self.phase_limit(expected);
        assert!(Instant::now() <= until, "fixture page ticks overdue");
    }

    #[cfg(target_os = "linux")]
    fn phase_limit(&self, expected: u32) -> Instant {
        let phase = &self.phase;
        assert!(phase.armed && !phase.flushing, "fixture page not ready");
        assert_eq!(phase.seen, expected, "fixture page tick count");
        let at = phase.last.expect("fixture missing last page Ping");
        assert!(at <= Instant::now(), "fixture page Ping in the future");
        phase.check_tick(self.ready, at, PING * expected);
        phase.guard()
    }

    async fn request(&mut self, value: Value) {
        send_checked(&mut self.page, Kind::Text, value.to_string().as_bytes()).await;
        let actual: Value = serde_json::from_str(&next_text(&mut self.peer).await).unwrap();
        assert_eq!(actual, value);
    }

    async fn reply(&mut self, value: Value) {
        self.peer
            .send(Message::text(value.to_string()))
            .await
            .unwrap();
        let actual: Value = serde_json::from_str(&self.page.next_text().await).unwrap();
        assert_eq!(actual, value);
    }

    async fn hello(&mut self) {
        self.request(json!({"op":"hello","id":1})).await;
        let result = json!({"readonly": self.page.info["readonly"] == true});
        self.reply(json!({"kind":"response","id":1,"ok":true,"result":result}))
            .await;
    }

    async fn small(&mut self, id: u64) {
        #[cfg(target_os = "linux")]
        self.phase.check_gap();
        // A pending probe precedes this request in FIFO order. While the id is
        // outstanding there is no new probe, and the full reply resets its clock.
        let deadline = Instant::now() + STEP_TIMEOUT;
        tokio::time::timeout_at(deadline.into(), async {
            let value = json!({"op":"get_config","id":id});
            send_checked(&mut self.page, Kind::Text, value.to_string().as_bytes()).await;
            let mut frame = next_message(&mut self.peer).await;
            if let Message::Ping(data) = frame {
                let serial = u64::from_be_bytes(data.as_ref().try_into().unwrap());
                assert_ne!(serial, 0);
                self.peer.flush().await.unwrap();
                frame = next_message(&mut self.peer).await;
            }
            let Message::Text(text) = frame else {
                panic!("missing small RPC");
            };
            assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), value);
            self.reply(json!({"kind":"response","id":id,"ok":true,"result":{}}))
                .await;
        })
        .await
        .unwrap();
        assert!(Instant::now() <= deadline);
        #[cfg(target_os = "linux")]
        self.phase.check_gap();
    }

    async fn close(mut self) {
        self.page.ws.close(None).await.unwrap();
        assert!(next_message(&mut self.peer).await.is_close());
    }
}

// No application frames are expected during this interval. Flush both sides' Pongs.
async fn controls(ws: &mut Ws) {
    loop {
        let msg = ws.next().await.unwrap().unwrap();
        assert!(matches!(msg, Message::Ping(_) | Message::Pong(_)));
        ws.flush().await.unwrap();
    }
}

#[cfg(target_os = "linux")]
async fn page_controls(ws: &mut Ws, phase: &mut PagePhase, ready: Instant) {
    if !phase.armed {
        return controls(ws).await;
    }
    loop {
        phase.tick(ws, ready).await;
    }
}

async fn keep_live(pairs: &mut [Pair]) {
    futures_util::future::join_all(pairs.iter_mut().map(|pair| async move {
        #[cfg(target_os = "linux")]
        let page = page_controls(&mut pair.page.ws, &mut pair.phase, pair.ready);
        #[cfg(not(target_os = "linux"))]
        let page = controls(&mut pair.page.ws);
        tokio::join!(page, controls(&mut pair.peer));
    }))
    .await;
}

async fn expect_close(ws: &mut Ws, code: u16) {
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), code);
                return;
            }
            Message::Ping(_) => ws.flush().await.unwrap(),
            _ => panic!("unexpected data while waiting for close"),
        }
    }
}

#[cfg(target_os = "linux")]
async fn stop_cleanly(env: &Env, mut web: Web, shared: Option<Instant>) {
    let pid = web.pid();
    let record = env.state_dir().join(format!("web/instances/{pid}.json"));
    assert!(record.exists());
    assert!(child_pids(pid).is_empty());
    let deadline = shared.unwrap_or_else(|| Instant::now() + STEP_TIMEOUT);
    assert!(Instant::now() < deadline, "fixture missed stop deadline");
    assert!(ref_sys::terminate(pid));
    let status = tokio::time::timeout_at(deadline.into(), web.wait_exit())
        .await
        .unwrap();
    assert!(Instant::now() <= deadline);
    assert_eq!(status.code(), Some(0));
    assert!(process_gone(pid));
    assert!(!record.try_exists().unwrap());
    let listener = TcpStream::connect((LOOPBACK, web.port));
    let err = tokio::time::timeout_at(deadline.into(), listener)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused);

    // One Web per Env here. Web::stderr defaults to empty on a failed read,
    // which cannot establish the absence of either drain warning.
    let mut logs = std::fs::read_dir(&env.dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_str().unwrap();
            name.starts_with("stderr-") && name.ends_with(".log")
        });
    let warnings = std::fs::read_to_string(logs.next().unwrap().path()).unwrap();
    assert!(logs.next().is_none());
    for warning in [
        "ref-web: HTTP drain timed out; closing remaining connections on exit",
        "ref-web: some tabs did not close in time",
    ] {
        assert_eq!(warnings.lines().filter(|line| *line == warning).count(), 0);
    }
    assert!(Instant::now() <= deadline);
}

async fn refuse_extra(web: &Web, listener: &TcpListener, immediate: bool) {
    let mut extra = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    assert_eq!(extra.info["channel_control"], true);
    if immediate {
        send_checked(&mut extra, Kind::Binary, CONNECT).await;
    }
    assert_eq!(extra.next_close().await, (BUSY, "bridge busy".into()));
    assert!(timeout(SETTLE, listener.accept()).await.is_err());
}

async fn check_both_pools(web: &Web, listener: &TcpListener, live: &mut Vec<Pair>) {
    for _ in 0..ACTIVE {
        live.push(Pair::open(web, listener, &web.key).await);
    }
    let mut waiting = Vec::new();
    for _ in 0..MAX_HANDSHAKES {
        let mut ws = web.ws().await;
        assert!(channel::parse_hello(&next_text(&mut ws).await).is_some());
        waiting.push(ws);
    }
    match web.try_ws(Some(web.origin()), None).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        }
        _ => panic!("expected HTTP rejection"),
    }
    for mut ws in waiting {
        ws.send(Message::text("bad handshake")).await.unwrap();
        assert!(next_message(&mut ws).await.is_close());
    }
    for immediate in [false, true] {
        refuse_extra(web, listener, immediate).await;
    }
    for (index, pair) in live.iter_mut().enumerate() {
        pair.small(100 + index as u64).await;
    }
    live.pop().unwrap().close().await;
    let mut observer = Pair::open(web, listener, OBSERVER).await;
    observer.hello().await;
    live.push(observer);
    refuse_extra(web, listener, true).await;
    live.last_mut().unwrap().small(2).await;
}

struct Blocked {
    reader: TestStream,
    healthy: Ws,
    started: Instant,
    length: usize,
    upstream: bool,
}

impl Blocked {
    async fn start(mut pair: Pair, upstream: bool) -> Self {
        pair.request(json!({"op":"get_config","id":7})).await;
        #[cfg(windows)]
        let (part, payload, started) = timeout(STEP_TIMEOUT, Self::fill(&mut pair, upstream))
            .await
            .expect("Windows write pressure setup timed out");
        #[cfg(not(windows))]
        let (part, payload) = {
            if upstream {
                let rpc = Self::padded_rpc(8, PAYLOAD);
                send_checked(&mut pair.page, Kind::Text, rpc.as_bytes()).await;
            } else {
                pair.peer
                    .send(Message::binary(vec![0; PAYLOAD]))
                    .await
                    .unwrap();
            }
            (PAYLOAD, PAYLOAD)
        };
        let (mut reader, healthy, overhead) = if upstream {
            (pair.peer.into_inner(), pair.page.ws, 0)
        } else {
            (pair.page.ws.into_inner(), pair.peer, channel::TAG_LEN)
        };
        // Header, mask (client only) and some body. Keep the window shut until exit/close.
        let mut prefix = [0; 32];
        timeout(STEP_TIMEOUT, reader.read_exact(&mut prefix))
            .await
            .unwrap()
            .unwrap();
        let header = if upstream { [0x81, 0xff] } else { [0x82, 127] };
        assert_eq!(prefix[..2], header);
        let size = u64::from_be_bytes(prefix[2..10].try_into().unwrap());
        assert_eq!(size, (part + overhead) as u64);
        #[cfg(not(windows))]
        let started = Instant::now();
        Self {
            reader,
            healthy,
            started,
            length: payload + overhead,
            upstream,
        }
    }

    fn padded_rpc(id: usize, bytes: usize) -> String {
        let mut rpc = format!(r#"{{"op":"get_config","id":{id},"pad":""#);
        rpc.push_str(&"x".repeat(bytes - rpc.len() - 2));
        rpc.push_str("\"}");
        rpc
    }

    // Winsock can queue both 4 MiB writes even with SO_RCVBUF constrained.
    // Coalesce a Ping with each frame. A Pong means the pump got past that
    // write. Silence is only a candidate: require both timed close and truncation.
    #[cfg(windows)]
    async fn fill(pair: &mut Pair, upstream: bool) -> (usize, usize, Instant) {
        const PART: usize = 64 << 10;
        const MAX_BYTES: usize = 8 * PAYLOAD;
        for index in 0..MAX_BYTES / PART {
            let (ws, data) = if upstream {
                let rpc = Self::padded_rpc(8 + index, PART);
                let wire = pair.page.seal(Kind::Text, rpc.as_bytes());
                (&mut pair.page.ws, Message::binary(wire))
            } else {
                (&mut pair.peer, Message::binary(vec![0; PART]))
            };
            let marker = index.to_be_bytes().to_vec();
            let started = Instant::now();
            ws.feed(data).await.unwrap();
            ws.send(Message::Ping(marker.clone().into())).await.unwrap();
            match timeout(SETTLE, ws.next()).await {
                Err(_) => return (PART, (index + 1) * PART, started),
                Ok(frame) => assert_eq!(frame.unwrap().unwrap(), Message::Pong(marker.into())),
            }
        }
        panic!("Winsock accepted {MAX_BYTES} bytes: upstream={upstream}");
    }

    async fn write_timeout(&mut self) {
        let until = self.started + SILENCE + SLACK;
        let wait = async {
            if self.upstream {
                expect_close(&mut self.healthy, BACKEND_LOST).await;
            } else {
                // The outstanding RPC suppresses upstream Ping, not the downlink write limit.
                assert!(self.healthy.next().await.unwrap().unwrap().is_close());
            }
        };
        tokio::time::timeout_at(until.into(), wait)
            .await
            .unwrap_or_else(|_| {
                let upstream = self.upstream;
                let length = self.length;
                panic!("missing write timeout close: upstream={upstream} length={length}");
            });
        elapsed_near(self.started, SILENCE);
    }

    async fn verify_truncated(mut self) {
        let mut tail = Vec::new();
        timeout(STEP_TIMEOUT, self.reader.read_to_end(&mut tail))
            .await
            .unwrap()
            .unwrap();
        assert!(32 + tail.len() < self.length, "write was not blocked");
    }
}

async fn replace(web: &Web, listener: &TcpListener, live: &[Pair]) -> Pair {
    let mut replacement = Pair::open(web, listener, &web.key).await;
    replacement.small(3).await;
    assert_eq!(live.len(), ACTIVE - 1);
    refuse_extra(web, listener, false).await;
    replacement
}

async fn write_round(web: &Web, listener: &TcpListener, live: &mut Vec<Pair>, up: bool) {
    let last = live.pop().unwrap();
    last.close().await;
    let pair = replace(web, listener, live).await;
    let (side, rest) = live.split_first_mut().unwrap();
    #[cfg(target_os = "linux")]
    let expected = if up { 2 } else { 4 };
    let round = async {
        let mut blocked = Blocked::start(pair, up).await;
        refuse_extra(web, listener, true).await;
        side.small(4).await;
        tokio::select! {
            _ = keep_live(std::slice::from_mut(side)) => unreachable!(),
            _ = blocked.write_timeout() => {}
        }
        #[cfg(target_os = "linux")]
        side.finish_ticks(expected).await;
        side.small(5).await;
        blocked.verify_truncated().await;
    };
    tokio::select! {
        _ = keep_live(rest) => unreachable!(),
        _ = round => {}
    }
    #[cfg(target_os = "linux")]
    futures_util::future::join_all(rest.iter_mut().map(|pair| pair.finish_ticks(expected))).await;
    let replacement = replace(web, listener, live).await;
    live.push(replacement);
}

async fn control_and_dial_deadlines() {
    let env = Env::new("dial-clock");
    let web = env.start(&["--observer-key", OBSERVER]).await;
    // Install only after startup. Observer discovery never spawns, and a
    // single explicit dial would hit the client's three-second limit first.
    let listener = listener().await;
    let dir = env.state_dir().join("instances");
    std::fs::create_dir_all(&dir).unwrap();
    for index in 0..64 {
        let info = ref_proto::InstanceInfo {
            pid: std::process::id(),
            port: listener.local_addr().unwrap().port(),
            bind: LOOPBACK.into(),
            allow_hosts: vec![],
            idle_timeout: ref_proto::IDLE_NEVER,
            started_at: index,
            version: ref_proto::APP_VERSION.into(),
            token: String::new(),
            observer_token: Some(BACKEND_TOKEN.into()),
        };
        let bytes = serde_json::to_vec(&info).unwrap();
        std::fs::write(dir.join(format!("{index}.json")), bytes).unwrap();
    }
    let mut dialing = Channel::sign_in_only(web.ws().await, OBSERVER)
        .await
        .unwrap();
    let mut idle = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    let start = Instant::now();
    send_checked(&mut dialing, Kind::Binary, CONNECT).await;
    let no_control = async {
        let first = idle.ws.next().await.unwrap().unwrap();
        assert!(first.is_ping());
        elapsed_near(start, PING);
        idle.ws.flush().await.unwrap();
        // The control timeout drops the socket. A final empty Ping may race it.
        let mut tail = Vec::new();
        idle.ws.into_inner().read_to_end(&mut tail).await.unwrap();
        assert!(tail.is_empty() || tail == [0x89, 0]);
        elapsed_near(start, SILENCE);
    };
    let dial = async {
        let mut hung = Vec::new();
        let deadline = PING + SILENCE;
        let stop = tokio::time::sleep(deadline - SLACK);
        tokio::pin!(stop);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                _ = dialing.ws.next() => panic!("dial ended before its total deadline"),
                tcp = listener.accept() => hung.push(tcp.unwrap().0),
            }
        }
        assert!(hung.len() > 50, "discovery did not stay in progress");
        let Event::Binary(data) = dialing.next_event().await else {
            panic!("missing dial error");
        };
        elapsed_near(start, deadline);
        let err: Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(err["op"], "upstream_error");
        assert_eq!(err["error"], "backend unavailable");
        assert_eq!(dialing.next_close().await.0, BACKEND_LOST);
    };
    timeout(PING + SILENCE + STEP_TIMEOUT, async {
        tokio::join!(no_control, dial)
    })
    .await
    .unwrap();
    #[cfg(target_os = "linux")]
    stop_cleanly(&env, web, None).await;
}

#[tokio::test]
async fn admission_survives_reconnect_and_backpressure() {
    control_and_dial_deadlines().await;
    let env = Env::new("backpressure");
    let listener = listener().await;
    let web = controlled_web(&env, &listener).await;
    let mut live = Vec::new();
    check_both_pools(&web, &listener, &mut live).await;
    #[cfg(target_os = "linux")]
    {
        assert_eq!(live.len(), ACTIVE);
        // Only the last slot (observer, then replacements) changes hands.
        for pair in &mut live[..ACTIVE - 1] {
            pair.arm_ticks();
        }
    }
    for upstream in [true, false] {
        write_round(&web, &listener, &mut live, upstream).await;
    }
    #[cfg(target_os = "linux")]
    {
        use futures_util::future::join_all;

        let mut blocked = Blocked::start(live.pop().unwrap(), false).await;
        assert_eq!(live.len(), ACTIVE - 1);
        let batch = Instant::now();
        join_all(live.iter_mut().map(|pair| pair.small(6))).await;
        let limit = live
            .iter()
            .map(|pair| pair.phase_limit(4))
            .fold(batch + PING - SLACK, Instant::min);
        let deadline = Instant::now() + STEP_TIMEOUT;
        assert!(deadline < limit, "fixture lacks a full page shutdown gap");
        tokio::time::timeout_at(deadline.into(), async {
            tokio::join!(
                biased;
                stop_cleanly(&env, web, Some(deadline)),
                join_all(live.into_iter().map(Pair::expect_shutdown)),
                async {
                    let close = blocked.healthy.next().await;
                    assert!(matches!(close, Some(Ok(Message::Close(None)))));
                },
            );
        })
        .await
        .unwrap();
        let finished = Instant::now();
        assert!(finished <= deadline && finished < limit);
        assert!(batch.elapsed() < PING - SLACK);
        blocked.verify_truncated().await;
    }
    assert!(timeout(SETTLE, listener.accept()).await.is_err());
}

impl Pair {
    #[cfg(target_os = "linux")]
    async fn expect_shutdown(mut self) {
        // The RPC fences only the upstream probe. A racing page tick would
        // invalidate this observation; don't skip frames or Pong after stop.
        let page = async {
            let Some(Ok(Message::Close(Some(frame)))) = self.page.ws.next().await else {
                panic!("missing page shutdown close");
            };
            assert_eq!(u16::from(frame.code), 1001);
            assert_eq!(frame.reason.as_str(), "ref-web is shutting down");
        };
        let peer = async {
            let close = self.peer.next().await;
            assert!(matches!(close, Some(Ok(Message::Close(None)))));
        };
        tokio::join!(page, peer);
    }

    // Read Ping below tungstenite: even a later unrelated send must not auto-Pong.
    async fn probe(&mut self, since: Instant, serial: u64) -> Instant {
        let mut frame = [0; 14];
        let deadline = since + PING + SLACK;
        assert!(Instant::now() < since + PING - SLACK);
        let read = self.peer.get_mut().read_exact(&mut frame);
        let received = tokio::select! {
            biased;
            _ = controls(&mut self.page.ws) => unreachable!(),
            result = tokio::time::timeout_at(deadline.into(), read) => {
                let at = Instant::now();
                result.unwrap().unwrap();
                at
            }
        };
        assert!(received.duration_since(since).abs_diff(PING) <= SLACK);
        assert_eq!(&frame[..2], &[0x89, 0x88]);
        for i in 0..8 {
            assert_eq!(frame[6 + i] ^ frame[2 + i % 4], serial.to_be_bytes()[i]);
        }
        received
    }

    async fn pong(&mut self, serial: u64) {
        let data = serial.to_be_bytes().to_vec();
        self.peer.send(Message::Pong(data.into())).await.unwrap();
    }

    async fn quiet(&mut self, duration: Duration) {
        let until = Instant::now() + duration;
        #[cfg(target_os = "linux")]
        let page = page_controls(&mut self.page.ws, &mut self.phase, self.ready);
        #[cfg(not(target_os = "linux"))]
        let page = controls(&mut self.page.ws);
        tokio::select! {
            biased;
            _ = self.peer.get_mut().read_u8() => panic!("unexpected upstream traffic or EOF"),
            _ = page => unreachable!(),
            _ = tokio::time::sleep_until(until.into()) => {}
        }
    }

    fn probe_failure(event: Option<Result<Message, WsError>>) -> String {
        match event {
            None => "eof".into(),
            Some(Err(WsError::Io(e))) => format!("I/O {:?}", e.kind()),
            Some(Err(WsError::Protocol(_))) => "protocol error".into(),
            Some(Err(_)) => "websocket error".into(),
            Some(Ok(Message::Close(_))) => "empty close".into(),
            Some(Ok(_)) => "unexpected frame".into(),
        }
    }

    async fn expires(mut self, ping: Instant) {
        let deadline = ping + SILENCE + SLACK;
        assert!(Instant::now() < ping + SILENCE - SLACK);
        let page = async {
            let mut pongs = 0;
            loop {
                let event = self.page.ws.next().await;
                let at = Instant::now();
                match event {
                    Some(Ok(Message::Ping(data))) if data.is_empty() => {
                        self.page.ws.flush().await.unwrap();
                        pongs += 1;
                    }
                    Some(Ok(Message::Close(Some(frame)))) => {
                        assert!(at.duration_since(ping).abs_diff(SILENCE) <= SLACK);
                        assert_eq!(u16::from(frame.code), BACKEND_LOST);
                        assert_eq!(frame.reason.as_str(), "backend connection closed");
                        break;
                    }
                    other => {
                        let kind = Self::probe_failure(other);
                        let elapsed = at.duration_since(ping);
                        panic!("missing probe close: {kind}, {elapsed:?}, pongs={pongs}");
                    }
                }
            }
        };
        let peer = async {
            let mut byte = [0];
            let read = self.peer.get_mut().read(&mut byte).await;
            elapsed_near(ping, SILENCE);
            assert_eq!(read.unwrap(), 0);
        };
        tokio::time::timeout_at(deadline.into(), async { tokio::join!(page, peer) })
            .await
            .unwrap();
    }

    async fn pending_image(&mut self) -> Instant {
        let start = Instant::now();
        self.request(json!({
            "id":4, "op":"get_image", "session_id":"s", "image_id":"m:0:0"
        }))
        .await;
        start
    }

    async fn image_timeout(&mut self, start: Instant) {
        let before = start + SILENCE - SLACK;
        drive_control(&mut self.page.ws, before.into()).await;
        let reply: Value = serde_json::from_str(&self.page.next_text().await).unwrap();
        elapsed_near(start, SILENCE);
        assert_eq!(reply["id"], 4);
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["code"], "preview_timeout");
    }
}

async fn reverse_replies(mut pair: Pair, ok: bool) {
    let first = pair.probe(pair.ready, 1).await;
    for id in [7, 8] {
        pair.request(json!({"id":id,"op":"get_config"})).await;
    }
    pair.quiet(SILENCE + SLACK).await;
    assert!(first.elapsed() > SILENCE);
    pair.pong(1).await;
    pair.reply(json!({"kind":"sessions","sessions":[]})).await;
    pair.reply(json!({"kind":"response","id":99,"ok":false}))
        .await;
    pair.reply(json!({"kind":"response","id":8,"ok":true,"result":{}}))
        .await;
    pair.quiet(PING + SLACK).await;
    let last = Instant::now();
    pair.reply(json!({"kind":"response","id":7,"ok":ok,"result":{}}))
        .await;
    pair.quiet(STEP_TIMEOUT).await;
    pair.pong(1).await;
    pair.probe(last, 2).await;
    pair.quiet(STEP_TIMEOUT).await;
    let reset = Instant::now();
    if ok {
        pair.pong(2).await;
    } else {
        pair.peer
            .send(Message::binary(b"done".to_vec()))
            .await
            .unwrap();
        assert_eq!(
            pair.page.next_event().await,
            Event::Binary(b"done".to_vec())
        );
    }
    let ping = pair.probe(reset, 3).await;
    pair.quiet(STEP_TIMEOUT).await;
    pair.pong(2).await;
    pair.pong(99).await;
    pair.expires(ping).await;
}

async fn non_rpc_controls(mut pair: Pair) {
    pair.hello().await;
    pair.request(json!({"op":"get_config"})).await;
    let invalid = br#"{"id":3,"op":"get_image","session_id":"s","image_id":"bad"}"#;
    send_checked(&mut pair.page, Kind::Text, invalid).await;
    let error: Value = serde_json::from_str(&pair.page.next_text().await).unwrap();
    assert_eq!(error["id"], 3);
    assert_eq!(error["code"], "preview_unbound");
    let start = pair.pending_image().await;
    pair.probe(start, 1).await;
    pair.quiet(STEP_TIMEOUT).await;
    let reset = Instant::now();
    pair.pong(1).await;
    pair.image_timeout(start).await;
    // The timed-out image id is still a tombstone.
    pair.probe(reset, 2).await;
    pair.pong(2).await;
    pair.small(5).await;
    pair.close().await;
}

#[tokio::test]
async fn wire_probe_resumes_after_last_response() {
    let env = Env::new("wire-probe");
    let listener = listener().await;
    let web = controlled_web(&env, &listener).await;
    let mut side = Pair::open(&web, &listener, &web.key).await;
    let success = Pair::open(&web, &listener, &web.key).await;
    let failure = Pair::open(&web, &listener, &web.key).await;
    let image = Pair::open(&web, &listener, &web.key).await;
    let cases = async {
        tokio::join!(
            reverse_replies(success, true),
            reverse_replies(failure, false),
            non_rpc_controls(image),
        );
    };
    tokio::select! {
        _ = keep_live(std::slice::from_mut(&mut side)) => unreachable!(),
        _ = cases => {}
    }
    side.small(9).await;
    side.close().await;
    assert!(timeout(SETTLE, listener.accept()).await.is_err());
    #[cfg(target_os = "linux")]
    stop_cleanly(&env, web, None).await;
}

const HEADER: &[u8] = &[0x81, 126, 1, 0];
const BODY: &[u8] = &[0x81, 126, 1, 0, b'{'];
const FRAGMENT: &[u8] = &[0x01, 1, b'a'];
const PARTIALS: [&[u8]; 4] = [&[], HEADER, BODY, FRAGMENT];
const UPSTREAM_CAP: usize = 128 << 20;

async fn rpc_limit(mut pair: Pair, frame: &[u8]) {
    pair.request(json!({"op":"get_config","id":7})).await;
    pair.peer.get_mut().write_all(frame).await.unwrap();
    assert_eq!(
        pair.page.next_close().await,
        (LIMIT, "upstream limit".into())
    );
}

async fn rpc_limits(web: &Web, listener: &TcpListener) {
    let open = || Pair::open(web, listener, &web.key);
    let mut oversized = vec![0x82, 127];
    oversized.extend_from_slice(&(UPSTREAM_CAP as u64 + 1).to_be_bytes());
    rpc_limit(open().await, &oversized).await;
    let meta = json!({"kind":"x".repeat(257)}).to_string();
    let mut frame = vec![0x81, 126];
    frame.extend_from_slice(&(meta.len() as u16).to_be_bytes());
    frame.extend_from_slice(meta.as_bytes());
    rpc_limit(open().await, &frame).await;

    if !cfg!(debug_assertions) {
        // One non-final binary frame of exactly M bytes, then a one-byte continuation.
        let mut pair = open().await;
        pair.request(json!({"op":"get_config","id":7})).await;
        let raw = pair.peer.get_mut();
        raw.write_all(&[0x02, 127]).await.unwrap();
        raw.write_all(&(UPSTREAM_CAP as u64).to_be_bytes())
            .await
            .unwrap();
        let block = vec![0; 1 << 20];
        for _ in 0..UPSTREAM_CAP / block.len() {
            timeout(STEP_TIMEOUT, raw.write_all(&block))
                .await
                .unwrap()
                .unwrap();
        }
        raw.write_all(&[0x80, 1, 0]).await.unwrap();
        assert_eq!(
            pair.page.next_close().await,
            (LIMIT, "upstream limit".into())
        );
    }
}

async fn idle_partial(mut pair: Pair, frame: &[u8]) {
    let start = pair.ready;
    pair.peer.get_mut().write_all(frame).await.unwrap();
    let ping = pair.probe(start, 1).await;
    if frame == FRAGMENT {
        pair.quiet(STEP_TIMEOUT).await;
        pair.pong(9).await;
        pair.peer.send(Message::Ping(vec![1].into())).await.unwrap();
        let reply = next_message(&mut pair.peer).await;
        assert_eq!(reply, Message::Pong(vec![1].into()));
    }
    pair.expires(ping).await;
}

async fn unfinished_but_alive(mut pair: Pair) {
    let start = pair.ready;
    pair.peer.get_mut().write_all(FRAGMENT).await.unwrap();
    let mut since = start;
    for serial in 1..=3 {
        pair.probe(since, serial).await;
        pair.quiet(SLACK).await;
        since = Instant::now();
        pair.pong(serial).await;
    }
    assert!(start.elapsed() > PING + SILENCE);
    pair.peer
        .get_mut()
        .write_all(&[0x80, 1, b'b'])
        .await
        .unwrap();
    assert_eq!(pair.page.next_text().await, "ab");
    pair.small(2).await;
    pair.close().await;
}

async fn active_partial(mut pair: Pair, frame: &[u8], image: bool) -> Pair {
    #[cfg(target_os = "linux")]
    pair.phase.check_gap();
    pair.hello().await;
    pair.request(json!({"op":"get_config","id":7})).await;
    let start = Instant::now();
    #[cfg(target_os = "linux")]
    pair.phase.check_gap();
    if image {
        let requested = pair.pending_image().await;
        pair.peer.get_mut().write_all(frame).await.unwrap();
        pair.image_timeout(requested).await;
    } else {
        pair.peer.get_mut().write_all(frame).await.unwrap();
    }
    let hold = PING + SILENCE + STEP_TIMEOUT;
    pair.quiet(hold - start.elapsed()).await;
    // Force another successful forward on this very connection, without finishing the frame.
    pair.request(json!({"op":"get_config","id":8})).await;
    pair
}

async fn silent_page(mut pair: Pair) {
    let ready = pair.ready;
    let send_at = ready + SLACK + SLACK;
    let latest = ready + STEP_TIMEOUT;
    // Don't drive either WebSocket reader while waiting for the send phase.
    tokio::select! {
        biased;
        _ = pair.page.ws.get_mut().read_u8() => panic!("early page traffic or EOF"),
        _ = pair.peer.get_mut().read_u8() => panic!("early upstream traffic or EOF"),
        _ = tokio::time::sleep_until(send_at.into()) => {}
    }
    let request = json!({"op":"get_config","id":7});
    let sent = Instant::now();
    assert!((send_at..=latest).contains(&sent));
    let event = tokio::time::timeout_at(latest.into(), async {
        send_checked(&mut pair.page, Kind::Text, request.to_string().as_bytes()).await;
        pair.peer.next().await
    })
    .await;
    let received = Instant::now();
    assert!((sent..=latest).contains(&received));
    let mut raw = pair.page.ws.into_inner();
    let Ok(Some(Ok(Message::Text(text)))) = event else {
        panic!("missing silent page request");
    };
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), request);

    // The page ticker is anchored to pump startup, not to the last RPC.
    // Reading below tungstenite keeps the page silent even on the second Ping.
    let end = PING + SILENCE;
    let check_end = |at: Instant| {
        assert!(at.duration_since(ready).abs_diff(end) <= SLACK);
        assert!(at.duration_since(received) >= SILENCE);
    };
    let page = async {
        for tick in [PING, PING + PING] {
            let deadline = ready + tick + SLACK;
            for byte in [0x89, 0] {
                let read = tokio::time::timeout_at(deadline.into(), raw.read_u8()).await;
                let at = Instant::now();
                assert!(at.duration_since(ready).abs_diff(tick) <= SLACK);
                assert!(at.duration_since(sent) < SILENCE);
                assert_eq!(read.unwrap().unwrap(), byte);
            }
        }
        let mut byte = [0];
        let read = raw.read(&mut byte).await;
        check_end(Instant::now());
        assert_eq!(read.unwrap(), 0);
    };
    let peer = async {
        let close = pair.peer.next().await;
        check_end(Instant::now());
        assert!(matches!(close, Some(Ok(Message::Close(None)))));
    };
    let deadline = ready + end + SLACK;
    tokio::time::timeout_at(deadline.into(), async { tokio::join!(page, peer) })
        .await
        .unwrap();
}

#[tokio::test]
async fn partial_frames_stop_only_on_applicable_deadlines() {
    let env = Env::new("partial-clock");
    let listener = listener().await;
    let web = controlled_web(&env, &listener).await;
    rpc_limits(&web, &listener).await;
    let mut side = Pair::open(&web, &listener, &web.key).await;
    #[cfg(target_os = "linux")]
    side.arm_ticks();
    let mut active = Vec::new();
    let mut idle = Vec::new();
    #[cfg(target_os = "linux")]
    let mut stopping = Vec::new();
    for frame in PARTIALS {
        let open = || Pair::open(&web, &listener, &web.key);
        active.push(active_partial(open().await, frame, frame == BODY));
        #[cfg(target_os = "linux")]
        {
            let mut pair = open().await;
            pair.arm_ticks();
            stopping.push(active_partial(pair, frame, false));
        }
    }
    for frame in PARTIALS {
        let pair = Pair::open(&web, &listener, &web.key).await;
        idle.push(idle_partial(pair, frame));
    }
    let fragmented = Pair::open(&web, &listener, &web.key).await;
    let silent = Pair::open(&web, &listener, &web.key).await;
    assert!(side.ready.elapsed() < PING - SLACK, "late fixture setup");
    let cases = async {
        use futures_util::future::join_all;

        let active = async {
            for pair in join_all(active).await {
                pair.close().await;
            }
        };
        #[cfg(not(target_os = "linux"))]
        let stopping = Vec::<std::future::Ready<Pair>>::new();
        let (_, _, _, _, open) = tokio::join!(
            active,
            join_all(idle),
            silent_page(silent),
            unfinished_but_alive(fragmented),
            join_all(stopping),
        );
        open
    };
    let open = tokio::select! {
        _ = keep_live(std::slice::from_mut(&mut side)) => unreachable!(),
        open = cases => open,
    };
    #[cfg(target_os = "linux")]
    let mut open = open;
    #[cfg(target_os = "linux")]
    {
        assert_eq!(open.len(), PARTIALS.len());
        let pages = open.iter_mut().chain([&mut side]);
        futures_util::future::join_all(pages.map(|pair| pair.finish_ticks(3))).await;
    }
    side.small(9).await;
    let mut replacement = Pair::open(&web, &listener, &web.key).await;
    replacement.small(10).await;
    replacement.close().await;
    #[cfg(target_os = "linux")]
    {
        use futures_util::future::join_all;

        // Only the healthy page can round-trip. The partials have already
        // forwarded ids 7 and 8; leave both outstanding across shutdown.
        let batch = Instant::now();
        side.small(11).await;
        let limit = open
            .iter()
            .chain([&side])
            .map(|pair| pair.phase_limit(3))
            .fold(batch + PING - SLACK, Instant::min);
        let deadline = Instant::now() + STEP_TIMEOUT;
        assert!(deadline < limit, "fixture lacks a full page shutdown gap");
        let pages = open.into_iter().chain([side]);
        tokio::time::timeout_at(deadline.into(), async {
            tokio::join!(
                biased;
                stop_cleanly(&env, web, Some(deadline)),
                join_all(pages.map(Pair::expect_shutdown)),
            );
        })
        .await
        .unwrap();
        let finished = Instant::now();
        assert!(finished <= deadline && finished < limit);
        assert!(batch.elapsed() < PING - SLACK);
    }
    #[cfg(not(target_os = "linux"))]
    assert!(open.is_empty());
    assert!(timeout(SETTLE, listener.accept()).await.is_err());
}

#[cfg(target_os = "linux")]
async fn racing_upgrade(stream: &mut tokio::net::TcpStream) {
    use tokio_tungstenite::tungstenite::protocol::Role;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    let mut bytes = Vec::new();
    if let Err(e) = stream.read_to_end(&mut bytes).await {
        assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset);
    }
    // HTTP can drop an unfinished request before it reaches the handler.
    if bytes.is_empty() || bytes.starts_with(b"HTTP/1.1 503 ") {
        return;
    }
    assert!(bytes.starts_with(b"HTTP/1.1 101 "));
    let start = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    if start == bytes.len() {
        // Registration succeeded but cancellation won before OnUpgrade.
        return;
    }
    let mut socket = tokio_tungstenite::WebSocketStream::from_partially_read(
        stream,
        bytes.split_off(start),
        Role::Client,
        None,
    )
    .await;
    let first = socket.next().await.unwrap().unwrap();
    let close = if let Message::Text(hello) = first {
        assert!(channel::parse_hello(&hello).is_some());
        socket.next().await.unwrap().unwrap()
    } else {
        first
    };
    let Message::Close(Some(frame)) = close else {
        panic!("unexpected handshake frame during shutdown");
    };
    assert_eq!(frame.code, CloseCode::Away);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shutdown_racing_http_upgrade() {
    use std::io::ErrorKind;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    let env = Env::new("upgrade-stop");
    let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut web = env.start(&["--server", &url]).await;
    let accept = async {
        let tcp = listener.accept().await.unwrap().0;
        tokio_tungstenite::accept_async(tcp).await.unwrap()
    };
    let (mut live, backend) = tokio::join!(web.channel(), timeout(STEP_TIMEOUT, accept));
    let mut backend = backend.unwrap();
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: {LOOPBACK}:{}\r\nOrigin: {}\r\n\
         Connection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n",
        web.port,
        web.origin()
    );
    let mut racing = Vec::new();
    for _ in 0..MAX_HANDSHAKES {
        let mut tcp = TcpStream::connect((LOOPBACK, web.port)).await.unwrap();
        tcp.set_nodelay(true).unwrap();
        tcp.write_all(request.as_bytes()).await.unwrap();
        racing.push(tcp);
    }
    let mut signed_out = web.ws().await;
    let hello = next_text(&mut signed_out).await;
    assert!(channel::parse_hello(&hello).is_some());
    let pid = web.pid();
    let record = env.state_dir().join(format!("web/instances/{pid}.json"));
    assert!(record.exists());
    for (index, tcp) in racing.iter_mut().enumerate() {
        if index == MAX_HANDSHAKES / 2 {
            assert!(ref_sys::terminate(pid));
        }
        if let Err(e) = tcp.write_all(b"\r\n").await {
            assert!(index >= MAX_HANDSHAKES / 2);
            assert!(matches!(
                e.kind(),
                ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
            ));
        }
    }
    assert!(web.wait_exit().await.success());
    assert!(!record.exists());
    let warnings = web.stderr();
    assert!(!warnings.contains("HTTP drain timed out"));
    assert!(!warnings.contains("some tabs did not close"));
    let going_away = (
        u16::from(CloseCode::Away),
        "ref-web is shutting down".to_owned(),
    );
    assert_eq!(live.next_close().await, going_away);
    let Message::Close(Some(frame)) = next_message(&mut signed_out).await else {
        panic!("waiting tab missed shutdown close");
    };
    assert_eq!(frame.code, CloseCode::Away);
    let closed = timeout(STEP_TIMEOUT, backend.next()).await.unwrap();
    assert!(matches!(closed, Some(Ok(Message::Close(_)))));
    assert!(timeout(SETTLE, listener.accept()).await.is_err());
    for tcp in &mut racing {
        timeout(STEP_TIMEOUT, racing_upgrade(tcp)).await.unwrap();
    }
    let err = TcpStream::connect((LOOPBACK, web.port)).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::ConnectionRefused);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn idle_sigterm_needs_no_drain_timeout() {
    let env = Env::new("idle-stop");
    let (mut web, _upstream) = web_with_fake_upstream(&env).await;
    assert!(ref_sys::terminate(web.pid()));
    let status = tokio::time::timeout(Duration::from_secs(2), web.wait_exit())
        .await
        .expect("idle server waited out shutdown grace");
    assert!(status.success());
    let warnings = web.stderr();
    assert!(!warnings.contains("HTTP drain timed out"));
    assert!(!warnings.contains("some tabs did not close"));
}

#[tokio::test]
async fn backend_cannot_impersonate_bridge_closes() {
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;

    let env = Env::new("reserved-closes");
    let listener = tokio::net::TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let server = format!("ws://{}/", listener.local_addr().unwrap());
    let web = env.start(&["--server", &server]).await;
    for confirmed in [false, true] {
        for code in [4400_u16, 4401, 4408, 4413, 4429, 4001] {
            let endpoint = async {
                let stream = listener.accept().await.unwrap().0;
                let mut peer = tokio_tungstenite::accept_async(stream).await.unwrap();
                assert!(peer.next().await.unwrap().unwrap().is_text());
                if confirmed {
                    let reply = r#"{"kind":"response","id":1,"ok":true,"result":{}}"#;
                    peer.send(Message::text(reply)).await.unwrap();
                }
                peer.close(Some(CloseFrame {
                    code: code.into(),
                    reason: "upstream reason".into(),
                }))
                .await
                .unwrap();
            };
            let page = async {
                let mut page = web.channel().await;
                page.send_text(r#"{"id":1,"op":"hello"}"#).await;
                if confirmed {
                    success(page.next_text().await, 1);
                }
                let expected = if code == 4001 {
                    (code, "upstream reason".to_string())
                } else {
                    (1011, "backend unavailable".to_string())
                };
                assert_eq!(page.next_close().await, expected);
            };
            tokio::join!(endpoint, page);
        }
    }
}

type LoaderGate = std::sync::Arc<
    std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
>;

async fn gated_backend(env: &Env, dir: &str) -> (ref_server::Running, LoaderGate) {
    let gate = LoaderGate::default();
    let slot = gate.clone();
    let mut options = ref_server::HubOptions::new(env.dir.join(dir));
    options.home = None;
    options.config_dir = None;
    options.state_dir = Some(env.dir.join(format!("{dir}-state")));
    options.config_loader = std::sync::Arc::new(move |_| {
        let armed = slot.lock().unwrap().take();
        if let Some((entered, release)) = armed {
            let _ = entered.send(());
            release
                .recv_timeout(Duration::from_secs(120))
                .expect("loader barrier");
        }
        ref_config::Config::default()
    });
    let (auth, _) = ref_server::ws::resolve_hosts(&[LOOPBACK.into()], BACKEND_TOKEN.into());
    let server = ref_server::start(options, LOOPBACK, 0, auth).await.unwrap();
    (server, gate)
}

async fn drive_control(ws: &mut Ws, until: tokio::time::Instant) {
    while let Ok(frame) = tokio::time::timeout_at(until, ws.next()).await {
        assert!(matches!(
            frame,
            Some(Ok(Message::Ping(_) | Message::Pong(_)))
        ));
        ws.flush().await.unwrap();
    }
}

fn success(frame: String, id: u64) {
    let value: Value = serde_json::from_str(&frame).unwrap();
    assert!(value["kind"] == "response" && value["ok"] == true && value["id"] == id);
}

#[tokio::test]
async fn long_rpc_keeps_its_original_connection() {
    let env = Env::new("long-rpc");
    // The real server awaits its config loader inline. A separate Hub keeps
    // the direct control independent of the bridge's config lock.
    let (a, gate_a) = gated_backend(&env, "a").await;
    let (b, gate_b) = gated_backend(&env, "b").await;
    let direct_url = format!("ws://{}/?token={BACKEND_TOKEN}", a.addr);
    let stream = tokio::net::TcpStream::connect(a.addr).await.unwrap();
    let (mut direct, _) = tokio_tungstenite::client_async(direct_url, TestStream::Plain(stream))
        .await
        .unwrap();
    let server = format!("ws://{}/", b.addr);
    let web = env
        .start(&["--server", &server, "--token", BACKEND_TOKEN])
        .await;
    let mut tab = web.channel().await;
    let mut other = web.channel().await;
    let hello = json!({
        "id":1,"op":"hello","client":"ref-web",
        "version":ref_proto::PROTOCOL_VERSION,"cwd":env.dir
    })
    .to_string();
    direct.send(Message::text(hello.clone())).await.unwrap();
    success(next_text(&mut direct).await, 1);
    let sessions: Value = serde_json::from_str(&next_text(&mut direct).await).unwrap();
    assert_eq!(sessions["kind"], "sessions");
    for page in [&mut tab, &mut other] {
        page.send_text(&hello).await;
        success(page.next_text().await, 1);
        let sessions: Value = serde_json::from_str(&page.next_text().await).unwrap();
        assert_eq!(sessions["kind"], "sessions");
    }
    let arm = |gate: &LoaderGate| {
        let (entered, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        *gate.lock().unwrap() = Some((entered, wait));
        (ready, release)
    };
    for (id, seconds) in [(2_u64, 70), (3, 100)] {
        let (ready_a, release_a) = arm(&gate_a);
        let (ready_b, release_b) = arm(&gate_b);
        let get = json!({"op":"get_config","id":id,"cwd":env.dir}).to_string();
        tab.send_text(&get).await;
        direct.send(Message::text(get)).await.unwrap();
        for ready in [ready_a, ready_b] {
            tokio::time::timeout(STEP_TIMEOUT, ready)
                .await
                .unwrap()
                .unwrap();
        }
        let small = json!({"op":"list_sessions","id":id}).to_string();
        other.send_text(&small).await;
        success(other.next_text().await, id);
        let hold = if cfg!(debug_assertions) {
            Duration::from_millis(seconds)
        } else {
            Duration::from_secs(seconds)
        };
        let until = tokio::time::Instant::now() + hold;
        tokio::join!(
            drive_control(&mut direct, until),
            drive_control(&mut tab.ws, until),
            drive_control(&mut other.ws, until),
        );
        release_a.send(()).unwrap();
        release_b.send(()).unwrap();
        success(next_text(&mut direct).await, id);
        success(tab.next_text().await, id);
        tab.send_text(r#"{"op":"list_sessions","id":9}"#).await;
        success(tab.next_text().await, 9);
    }
    drop((tab, other, direct));
    for server in [a, b] {
        server.hub.shutdown.cancel();
        tokio::time::timeout(STEP_TIMEOUT, server.task)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn an_oversized_pre_auth_frame_is_rejected_at_the_transport_before_buffering() {
    let env = Env::new("pre-auth-cap");
    let (web, upstream) = web_with_fake_upstream(&env).await;
    let mut stream = tokio::net::TcpStream::connect((LOOPBACK, web.port))
        .await
        .unwrap();
    let upgrade = format!(
        "GET /ws HTTP/1.1\r\n\
         Host: {LOOPBACK}:{}\r\n\
         Origin: {}\r\n\
         Connection: Upgrade\r\n\
         Upgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n",
        web.port,
        web.origin()
    );
    stream.write_all(upgrade.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 512];
    let hello_start = loop {
        let n = stream.read(&mut tmp).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let mut ws = tokio_tungstenite::WebSocketStream::from_partially_read(
        stream,
        buf.split_off(hello_start),
        tokio_tungstenite::tungstenite::protocol::Role::Client,
        None,
    )
    .await;
    let _hello = ws.next().await.unwrap().unwrap();
    let mut raw = ws.into_inner();

    // Send only the header + 16 payload bytes of a 1 MiB masked text frame. A server that buffers
    // 64 MiB before checking the 1 KiB limit waits for the missing megabyte (until the 10 s timeout).
    let mut header = Vec::new();
    header.push(0x81); // FIN + text
    header.push(0x80 | 127); // MASK + 64-bit length
    header.extend_from_slice(&(1_048_576u64).to_be_bytes());
    header.extend_from_slice(&[0u8; 4]); // zero mask key
    header.extend_from_slice(&[b'x'; 16]);
    raw.write_all(&header).await.unwrap();

    let mut ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
        raw,
        tokio_tungstenite::tungstenite::protocol::Role::Client,
        None,
    )
    .await;
    // Must close promptly (well under the 10 s handshake timeout) with 4400.
    let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("server stalled waiting for the rest of the 1 MiB frame")
        .expect("socket ended without close frame")
        .expect("socket error");
    match frame {
        Message::Close(Some(close)) => assert_eq!(u16::from(close.code), BAD_MESSAGE),
        other => panic!("expected close 4400, got {other:?}"),
    }
    assert!(!backend_was_contacted(&upstream));

    // After authentication succeeds, messages larger than 1 KiB are allowed.
    let mut signed_in = web.channel().await;
    let big = "a".repeat(4096);
    signed_in.send_text(&big).await;
    assert_eq!(signed_in.next_text().await, big);
}
