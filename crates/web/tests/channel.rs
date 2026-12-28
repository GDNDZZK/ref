//! The key handshake and the sealed frames on `/ws`, seen from a browser's side.

mod common;

use std::time::{Duration, Instant};

use common::channel::{Kind, MAC_LEN};
use common::*;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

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
    let mut extra = Channel::sign_in_only(web.ws().await, &web.key).await.unwrap();
    assert_eq!(extra.info["channel_control"], true);
    assert_eq!(extra.next_close().await, (4429, "bridge busy".into()));
    assert!(tokio::time::timeout(SETTLE, listener.accept()).await.is_err());
    // Even an incomplete upstream frame while a real RPC id is outstanding
    // must not prevent a tab close from releasing its active slot.
    use tokio::io::AsyncWriteExt as _;
    let (mut tab, mut old) = live.pop().unwrap();
    tab.send_text(r#"{"op":"get_config","id":7}"#).await;
    assert!(old.next().await.unwrap().unwrap().is_text());
    old.get_mut().write_all(&[0x81, 126, 1, 0, b'{']).await.unwrap();
    tokio::time::sleep(POLL_FAST).await;
    drop(tab);
    let closed = tokio::time::timeout(STEP_TIMEOUT, old.next()).await.unwrap();
    assert!(matches!(closed, Some(Ok(Message::Close(_)))));
    let _replacement = tokio::time::timeout(STEP_TIMEOUT, open()).await.unwrap();
}

#[cfg(target_os = "linux")]
async fn racing_upgrade(stream: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt as _;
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
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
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

type LoaderGate = std::sync::Arc<std::sync::Mutex<Option<(
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
)>>>;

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
            release.recv_timeout(Duration::from_secs(120)).expect("loader barrier");
        }
        ref_config::Config::default()
    });
    let (auth, _) = ref_server::ws::resolve_hosts(&[LOOPBACK.into()], BACKEND_TOKEN.into());
    let server = ref_server::start(options, LOOPBACK, 0, auth).await.unwrap();
    (server, gate)
}

async fn drive_control(ws: &mut Ws, until: tokio::time::Instant) {
    while let Ok(frame) = tokio::time::timeout_at(until, ws.next()).await {
        assert!(matches!(frame, Some(Ok(Message::Ping(_) | Message::Pong(_)))));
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
    let web = env.start(&["--server", &server, "--token", BACKEND_TOKEN]).await;
    let mut tab = web.channel().await;
    let mut other = web.channel().await;
    let hello = json!({
        "id":1,"op":"hello","client":"ref-web",
        "version":ref_proto::PROTOCOL_VERSION,"cwd":env.dir
    }).to_string();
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
            tokio::time::timeout(STEP_TIMEOUT, ready).await.unwrap().unwrap();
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
        tokio::time::timeout(STEP_TIMEOUT, server.task).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn an_oversized_pre_auth_frame_is_rejected_at_the_transport_before_buffering() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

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
