mod common;

use common::*;

const OWNER_KEY: &str = "owner-key-with-at-least-16-chars";
const OBSERVER_KEY: &str = "observer-key-at-least-16-chars";
const FULL_TOKEN: &str = "full-backend-token";
const OBSERVER_TOKEN: &str = "observer-backend-token";
const NO_BACKEND: &str = "ws://127.0.0.1:1/";

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_backend(env: &Env, port: u16, extra_args: &[&str]) -> ChildGuard {
    let web = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ref-web"));
    let server = web.with_file_name(format!("ref-server{}", std::env::consts::EXE_SUFFIX));
    let port_str = port.to_string();
    let mut command = std::process::Command::new(server);
    env.scope_startup(&mut command, true);
    let child = command
        .args(["--port", &port_str, "--idle-timeout", "-1"])
        .args(extra_args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    ChildGuard(startup_ok(child, "O01"))
}

#[cfg(unix)]
fn mode_of(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    startup_ok(std::fs::metadata(path), "O02")
        .permissions()
        .mode()
        & 0o777
}

fn assert_dual_urls(out: &str, full_key: &str, observer_key: &str) {
    let full_frag = format!("#key={full_key}");
    let obs_frag = format!("#key={observer_key}");
    let has_full = out
        .lines()
        .any(|l| l.starts_with("ref-web: full:") && l.contains(&full_frag));
    let has_ro = out
        .lines()
        .any(|l| l.starts_with("ref-web: read-only:") && l.contains(&obs_frag));
    assert!(has_full && has_ro, "O03");
}

fn live_backend_instance(env: &Env) -> Option<ref_proto::InstanceInfo> {
    let rd = std::fs::read_dir(env.state_dir().join("instances")).ok()?;
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(info) = serde_json::from_str::<ref_proto::InstanceInfo>(&raw)
            && ref_sys::pid_alive(info.pid)
        {
            return Some(info);
        }
    }
    None
}

async fn prove_direct(env: &mut Env, info: &ref_proto::InstanceInfo, until: tokio::time::Instant) {
    let endpoint = ref_client::Endpoint {
        url: format!("ws://{LOOPBACK}:{}/", info.port),
        token: Some(info.token.clone()),
    };
    let mut ws = startup_ok(ref_client::connect(&endpoint, STEP_TIMEOUT).await, "O04");
    let mut peer = StatusPeer::Direct(&mut ws);
    let hello = ref_proto::Request::Hello {
        client: "ref-server-cli".into(), // not a frontend, no idle/keepalive effect
        version: ref_proto::PROTOCOL_VERSION,
        cwd: env.startup_cwd(),
        token: Some(info.token.clone()),
        notify: Vec::new(),
        client_pid: None,
        relaunch_args: None,
        client_cwd: None,
    };
    match_hello(&peer.request(1, hello).await, info);
    env.prove_startup(peer, 2, until).await;
    startup_ok(ws.close(None).await, "O05");
}

async fn start_proved(env: &mut Env, extra_args: &[&str]) -> (ChildGuard, u16) {
    let port = free_port();
    let until = tokio::time::Instant::now() + STEP_TIMEOUT;
    let mut backend = spawn_backend(env, port, extra_args);
    startup_step(until, async {
        wait_until("O06", || {
            live_backend_instance(env)
                .and_then(|i| i.observer_token)
                .is_some()
        })
        .await;
        let info = env.direct_instance(&mut backend.0, port, -1);
        if !extra_args.is_empty() {
            assert!(
                info.token == FULL_TOKEN && info.observer_token.as_deref() == Some(OBSERVER_TOKEN),
                "O07"
            );
        }
        prove_direct(env, &info, until).await;
    })
    .await;
    (backend, port)
}

async fn retire(env: Env, mut web: Web, mut backend: ChildGuard, port: u16) {
    env.check_web(&mut web, None);
    startup_exit(async {
        #[cfg(unix)]
        {
            assert!(ref_sys::terminate(web.pid()), "O08");
            assert!(web.wait_exit().await.success(), "O09");
        }
        #[cfg(windows)]
        {
            web.kill_startup();
            assert!(web.wait_exit().await.code() == Some(1), "O10");
        }
    })
    .await;
    drop(web);
    // Idle -1: the same direct server must still be alive after Web has gone.
    env.direct_instance(&mut backend.0, port, -1);
    startup_exit(async {
        #[cfg(unix)]
        assert!(ref_sys::terminate(backend.0.id()), "O11");
        #[cfg(windows)]
        startup_ok(backend.0.kill(), "O12");
        wait_direct(&mut backend.0).await;
    })
    .await;
    drop(backend);
    env.finish_startup();
}

fn hello(id: u64, cwd: &str) -> String {
    serde_json::json!({
        "id": id,
        "op": "hello",
        "client": "ref-web-test",
        "version": ref_proto::PROTOCOL_VERSION,
        "cwd": cwd,
    })
    .to_string()
}

async fn send_hello(tab: &mut Channel, id: u64, cwd: &str) -> serde_json::Value {
    tab.send_text(&hello(id, cwd)).await;
    loop {
        let msg: serde_json::Value = serde_json::from_str(&tab.next_text().await).unwrap();
        if msg["kind"] == "response" && msg["id"] == id {
            return msg;
        }
    }
}

#[tokio::test]
async fn cli_rejects_missing_observer_token_equal_keys_and_short_observer_key() {
    let env = Env::new("obs-cli");

    for (url, full, observer) in [
        ("ws://private@server", FULL_TOKEN, OBSERVER_TOKEN),
        ("ws://user:private@server", FULL_TOKEN, OBSERVER_TOKEN),
        ("ws://server/?token=private", FULL_TOKEN, OBSERVER_TOKEN),
        (
            "wss://server/p?a=1&TOKeN=private",
            FULL_TOKEN,
            OBSERVER_TOKEN,
        ),
        ("ws://server?to%6ben=private", FULL_TOKEN, OBSERVER_TOKEN),
        ("ws://server/#private", FULL_TOKEN, OBSERVER_TOKEN),
        ("ws:///private", FULL_TOKEN, OBSERVER_TOKEN),
        ("https://private/", FULL_TOKEN, OBSERVER_TOKEN),
        (NO_BACKEND, "private&token=x", OBSERVER_TOKEN),
        (NO_BACKEND, FULL_TOKEN, "private#x"),
        (NO_BACKEND, FULL_TOKEN, "private\tx"),
        (NO_BACKEND, FULL_TOKEN, FULL_TOKEN),
    ] {
        let output = env.run(&[
            "--no-open",
            "--server",
            url,
            "--token",
            full,
            "--observer-token",
            observer,
        ]);
        assert!(!output.status.success());
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(err.contains("invalid --server") || err.contains("--observer-token must differ"));
        for secret in [url, "private", FULL_TOKEN, OBSERVER_TOKEN] {
            assert!(!err.contains(secret));
            assert!(!String::from_utf8_lossy(&output.stdout).contains(secret));
        }
        assert!(!env.state_dir().join("web/login-token").exists());
    }

    let missing_tok = env.run(&[
        "--no-open",
        "--server",
        NO_BACKEND,
        "--key",
        OWNER_KEY,
        "--observer-key",
        OBSERVER_KEY,
    ]);
    assert!(!missing_tok.status.success());
    let err = String::from_utf8_lossy(&missing_tok.stderr);
    assert!(err.contains("--observer-token"), "{err}");

    let same_key = env.run(&[
        "--no-open",
        "--server",
        NO_BACKEND,
        "--key",
        OWNER_KEY,
        "--observer-key",
        OWNER_KEY,
        "--observer-token",
        OBSERVER_TOKEN,
    ]);
    assert!(!same_key.status.success());
    let err = String::from_utf8_lossy(&same_key.stderr);
    assert!(
        err.contains("--observer-key must differ from --key"),
        "{err}"
    );

    let short_key = env.run(&[
        "--no-open",
        "--key",
        OWNER_KEY,
        "--observer-key",
        "too-short-obs",
    ]);
    assert!(!short_key.status.success());
    let err = String::from_utf8_lossy(&short_key.stderr);
    assert!(err.contains("at least 16 characters"), "{err}");
    assert!(!err.contains("too-short-obs"), "key leaked in error: {err}");
}

#[tokio::test]
async fn observer_handshake_reports_readonly_empty_cwd_and_blocks_explicit_switch() {
    let env = Env::new("obs-handshake");
    let upstream = fake_upstream().await;
    let url = format!("ws://{LOOPBACK}:{}/", upstream.port);
    let web = env
        .start(&[
            "--server",
            &url,
            "--token",
            FULL_TOKEN,
            "--observer-token",
            OBSERVER_TOKEN,
            "--key",
            OWNER_KEY,
            "--observer-key",
            OBSERVER_KEY,
        ])
        .await;

    // Owner handshake omits readonly and shows real cwd.
    let owner_tab = Channel::sign_in_only(web.ws().await, OWNER_KEY)
        .await
        .unwrap();
    assert!(owner_tab.info.get("readonly").is_none());
    assert!(!owner_tab.info["cwd"].as_str().unwrap().is_empty());
    drop(owner_tab);

    // Observer handshake gets readonly: true and empty cwd.
    let mut obs_tab = Channel::sign_in_only(web.ws().await, OBSERVER_KEY)
        .await
        .unwrap();
    assert_eq!(obs_tab.info["readonly"], true);
    assert_eq!(obs_tab.info["cwd"], "");

    // Observer cannot switch to an arbitrary Explicit backend URL.
    let rogue = fake_upstream().await;
    let rogue_url = format!("ws://{LOOPBACK}:{}/", rogue.port);
    let closed = obs_tab
        .connect_upstream("explicit", Some(&rogue_url), Some("x"))
        .await
        .unwrap_err();
    assert_eq!(closed, (1011, "backend unavailable".to_string()));
    let err = obs_tab.upstream_error.as_deref().unwrap();
    assert!(err.to_lowercase().contains("read-only"), "{err}");
    assert!(
        rogue.handshake_query.borrow().is_none(),
        "observer must never connect to caller-supplied explicit URL"
    );

    // CliDefault connects to the configured --server with --observer-token.
    let mut obs_tab2 = Channel::sign_in_only(web.ws().await, OBSERVER_KEY)
        .await
        .unwrap();
    obs_tab2
        .connect_upstream("cli_default", None, None)
        .await
        .unwrap();
    assert_eq!(
        upstream.handshake_query.borrow().as_deref(),
        Some(format!("token={OBSERVER_TOKEN}").as_str())
    );
}

#[tokio::test]
async fn observer_requires_confirmed_readonly_hello() {
    use futures_util::SinkExt as _;
    use serde_json::json;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let env = Env::new("obs-hello");
    let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let url = format!("ws://{}/path?tenant=test", listener.local_addr().unwrap());
    let web = env
        .start(&[
            "--server",
            &url,
            "--observer-token",
            OBSERVER_TOKEN,
            "--key",
            OWNER_KEY,
            "--observer-key",
            OBSERVER_KEY,
        ])
        .await;
    let pending_hello = || async {
        let accept = async {
            let stream = listener.accept().await.unwrap().0;
            tokio_tungstenite::accept_async(TestStream::Plain(stream))
                .await
                .unwrap()
        };
        let sign_in = async {
            Channel::sign_in(web.ws().await, OBSERVER_KEY)
                .await
                .unwrap()
        };
        let (mut tab, backend) = tokio::join!(sign_in, tokio::time::timeout(STEP_TIMEOUT, accept));
        let mut backend = backend.unwrap();
        let frame = hello(7, "");
        tab.send_text(&frame).await;
        assert_eq!(next_text(&mut backend).await, frame);
        (tab, backend)
    };

    // Withhold the hello reply. The very next frame at the backend must be a
    // close, not the pipelined request, even for a binary JSON payload.
    for binary in [false, true] {
        let (mut tab, mut backend) = pending_hello().await;
        let attach = r#"{"id":8,"op":"attach","session_id":"s"}"#;
        if binary {
            tab.send_binary(attach.as_bytes()).await;
        } else {
            tab.send_text(attach).await;
        }
        assert!(next_message(&mut backend).await.is_close());
        assert_eq!(tab.next_close().await.0, 4400);
    }

    for frame in [
        json!({"kind":"response", "ok":true, "id":7, "result":{"cwd":"owner"}}),
        json!({"kind":"response", "ok":true, "id":7, "result":{"readonly":false}}),
        json!({"kind":"response", "ok":true, "id":8, "result":{"readonly":true}}),
        json!({"kind":"response", "ok":false, "id":7, "error":"owner"}),
        json!({"kind":"sessions", "sessions":[]}),
        json!({"kind":"event", "session_id":"s", "event":{"type":"reset"}}),
        json!({"kind":"response", "ok":true, "id":7,
               "result":{"readonly":true, "image":{"data":"private"}}}),
    ] {
        let (mut tab, mut backend) = pending_hello().await;
        backend
            .send(Message::text(frame.to_string()))
            .await
            .unwrap();
        // next_close fails if *any* business frame was delivered before close.
        assert_eq!(tab.next_close().await, (4400, "bad frame".to_owned()));
    }
}

#[tokio::test]
async fn observer_never_spawns_local_backend_when_none_is_running() {
    let env = Env::new("obs-no-spawn");
    let web = env
        .start(&["--key", OWNER_KEY, "--observer-key", OBSERVER_KEY])
        .await;
    let mut obs_tab = Channel::sign_in_only(web.ws().await, OBSERVER_KEY)
        .await
        .unwrap();
    assert_eq!(obs_tab.info["readonly"], true);
    assert_eq!(obs_tab.info["cwd"], "");

    let closed = obs_tab
        .connect_upstream("auto", None, None)
        .await
        .unwrap_err();
    assert_eq!(closed, (1011, "backend unavailable".to_string()));
    let err = obs_tab.upstream_error.as_deref().unwrap();
    assert!(err.contains("no running backend"), "{err}");
    assert!(
        !env.state_dir().join("instances").exists(),
        "observer must never create instances dir or spawn ref-server"
    );
}

#[tokio::test]
async fn observer_connects_to_running_local_backend_and_server_enforces_read_only() {
    use serde_json::json;

    require_ref_server();
    let mut env = Env::for_startup("obs-local-backend", StartupRoute::DirectWithAuto).await;
    let (mut backend, port) = start_proved(
        &mut env,
        &["--token", FULL_TOKEN, "--observer-token", OBSERVER_TOKEN],
    )
    .await;
    let mut web = env
        .start(&["--key", OWNER_KEY, "--observer-key", OBSERVER_KEY])
        .await;
    env.check_web(&mut web, None);

    // Owner creates a live session first.
    let mut owner = startup_ok(
        Channel::sign_in_only(web.ws().await, OWNER_KEY).await,
        "O13",
    );
    startup_ok(owner.connect_upstream("auto", None, None).await, "O14");
    let cwd = env.startup_cwd();
    let owner_hello = send_hello(&mut owner, 1, &cwd).await;
    assert!(owner_hello["ok"] == true, "O15");
    let info = env.direct_instance(&mut backend.0, port, -1);
    match_hello(&owner_hello["result"], &info);
    env.check_web(&mut web, None);

    let create = json!({"id": 2, "op": "create_session", "cwd": cwd, "name": "obs-view"});
    let created = rpc(&mut owner, create).await;
    assert!(created["ok"] == true, "O16");
    let sid = created["result"]["session"]["id"].as_str().expect("O17");

    // Observer connects via Auto -> discovers running backend's observer_token.
    let mut obs = startup_ok(
        Channel::sign_in_only(web.ws().await, OBSERVER_KEY).await,
        "O18",
    );
    startup_ok(obs.connect_upstream("auto", None, None).await, "O19");
    let obs_hello = send_hello(&mut obs, 1, &cwd).await;
    assert!(obs_hello["ok"] == true, "O20");
    assert!(obs_hello["result"]["readonly"] == true, "O21");
    assert!(obs_hello["result"]["cwd"] == "", "O22");

    // Observer can list sessions and attach (with attached forced to 0).
    let list = rpc(&mut obs, json!({"id": 2, "op": "list_sessions"})).await;
    assert!(list["ok"] == true, "O23");
    let sessions = list["result"]["sessions"].as_array().expect("O24");
    assert!(sessions.len() == 1 && sessions[0]["id"] == sid, "O25");
    let attach = json!({"id": 3, "op": "attach", "session_id": sid, "foreground": true});
    let attached = rpc(&mut obs, attach).await;
    assert!(attached["ok"] == true, "O26");
    assert!(
        attached["result"]["snapshot"]["info"]["attached"] == 0,
        "O27"
    );

    // Mutating requests and image reads are rejected with ERR_READ_ONLY.
    let create = json!({"id": 4, "op": "create_session", "cwd": cwd});
    let refused = rpc(&mut obs, create).await;
    assert!(
        refused["ok"] == false && refused["code"] == ref_proto::ERR_READ_ONLY,
        "O28"
    );
    let image = json!({
        "id": 5, "op": "get_image", "session_id": sid,
        "image_id": format!("message:m0:{}", "a".repeat(64)),
    });
    let denied = rpc(&mut obs, image).await;
    assert!(
        denied["ok"] == false && denied["code"] == ref_proto::ERR_READ_ONLY,
        "O29"
    );
    assert!(denied["result"].is_null(), "O30");
    drop(obs);
    drop(owner);
    retire(env, web, backend, port).await;
}

async fn rpc(tab: &mut Channel, request: serde_json::Value) -> serde_json::Value {
    tab.send_text(&request.to_string()).await;
    loop {
        let msg: serde_json::Value = serde_json::from_str(&tab.next_text().await).unwrap();
        if msg["kind"] == "response" && msg["id"] == request["id"] {
            return msg;
        }
    }
}

// Use an in-process backend to seed one stored image without sending a prompt to a model.
#[tokio::test]
async fn observer_images_are_live_only_and_never_reuse_owner_links() {
    use serde_json::json;

    let env = Env::new("obs-images");
    let mut options = ref_server::HubOptions::new(env.dir.join("server-data"));
    options.home = None;
    options.config_loader = std::sync::Arc::new(|_| ref_config::Config::default());
    let (auth, _) = ref_server::ws::resolve_hosts(&[LOOPBACK.into()], FULL_TOKEN.into());
    let auth = auth.with_observer_token(Some(OBSERVER_TOKEN.into()));
    let running = ref_server::start(options, LOOPBACK, 0, auth).await.unwrap();
    let url = format!("ws://{}/", running.addr);
    let web = env
        .start(&[
            "--server",
            &url,
            "--token",
            FULL_TOKEN,
            "--observer-token",
            OBSERVER_TOKEN,
            "--key",
            OWNER_KEY,
            "--observer-key",
            OBSERVER_KEY,
        ])
        .await;
    let mut owner = Channel::sign_in(web.ws().await, OWNER_KEY).await.unwrap();
    let cwd = env.dir.to_string_lossy().into_owned();
    assert_eq!(send_hello(&mut owner, 1, &cwd).await["ok"], true);
    let created = rpc(
        &mut owner,
        json!({"id": 2, "op": "create_session", "cwd": cwd}),
    )
    .await;
    let sid = created["result"]["session"]["id"].as_str().unwrap();
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let message = ref_server::session::user_message(
        ref_proto::MessageSource::Human,
        "attachment".into(),
        vec![ref_proto::ImageData::new("image/png", png)],
    );
    let image_id = ref_proto::image_id(&message.id, 1, 0);
    let session = running.hub.session(sid).unwrap();
    session.lock().messages.push(message);
    ref_server::ops::persist(&running.hub, &session);

    let mut observer = Channel::sign_in(web.ws().await, OBSERVER_KEY)
        .await
        .unwrap();
    assert_eq!(
        send_hello(&mut observer, 1, &cwd).await["result"]["readonly"],
        true
    );
    let list = rpc(&mut observer, json!({"id": 2, "op": "list_sessions"})).await;
    assert_eq!(list["result"]["sessions"][0]["id"], sid);
    let request = json!({"id": 3, "op": "get_image", "session_id": sid, "image_id": image_id});
    let full = rpc(&mut owner, request.clone()).await;
    let view = rpc(&mut observer, request).await;
    for response in [&full, &view] {
        assert_eq!(response["ok"], true);
        let link = &response["result"]["image"];
        assert_eq!(link["mime"], "image/png");
        assert!(link.get("data").is_none());
    }
    let link = &view["result"]["image"];
    for field in ["object", "bind"] {
        assert_ne!(link[field], full["result"]["image"][field]);
    }
    assert_eq!(link["stable"], true);
    let bind = web
        .http
        .post(web.url("/api/image/v1/bind"))
        .header("origin", web.origin())
        .header("content-type", "application/json")
        .body(json!({"bind": link["bind"]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(bind.status(), 204);
    let cookie = bind.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let obs_path = format!("/api/image/v1/{}", link["object"].as_str().unwrap());
    let owner_path = format!(
        "/api/image/v1/{}",
        full["result"]["image"]["object"].as_str().unwrap()
    );
    let get = |path: &str| web.http.get(web.url(path)).header("cookie", cookie);
    let image = get(&obs_path).send().await.unwrap();
    assert_eq!(image.status(), 200);
    // Observer cookie cannot fetch owner-only objects even if it knows the object id.
    let forbidden = get(&owner_path).send().await.unwrap();
    assert_eq!(forbidden.status(), 404);

    let close = rpc(
        &mut owner,
        json!({"id": 4, "op": "close", "session_id": sid}),
    )
    .await;
    assert_eq!(close["ok"], true);
    let empty = rpc(&mut observer, json!({"id": 4, "op": "list_sessions"})).await;
    assert_eq!(empty["result"]["sessions"], json!([]));
    let denied = rpc(
        &mut observer,
        json!({
            "id": 5, "op": "get_image", "session_id": sid, "image_id": image_id,
        }),
    )
    .await;
    assert_eq!(denied["ok"], false);
    assert!(denied["result"].is_null());
    // Already cached immutable observer image still revalidates cleanly via ETag.
    let cached = get(&obs_path)
        .header("if-none-match", image.headers()["etag"].clone())
        .send()
        .await
        .unwrap();
    assert_eq!(cached.status(), 304);
}

#[tokio::test]
async fn default_startup_auto_creates_observer_key_prints_both_urls_and_authenticates() {
    require_ref_server();
    let mut env = Env::for_startup("obs-auto-default", StartupRoute::Direct).await;
    let (mut backend, port) = start_proved(&mut env, &[]).await;
    let mut web = env.start(&[]).await;
    env.check_web(&mut web, None);
    let login_path = env.state_dir().join("web/login-token");
    let obs_path = env.state_dir().join("web/observer-token");
    let login_token = startup_ok(std::fs::read_to_string(&login_path), "O31");
    let obs_key = startup_ok(std::fs::read_to_string(&obs_path), "O32");
    assert!(
        !login_token.is_empty() && !obs_key.is_empty() && obs_key != login_token,
        "O33"
    );
    #[cfg(unix)]
    {
        assert!(mode_of(&login_path) == 0o600, "O34");
        assert!(mode_of(&obs_path) == 0o600, "O35");
    }
    assert_dual_urls(&web.stdout(), &login_token, &obs_key);

    let mut obs = startup_ok(Channel::sign_in_only(web.ws().await, &obs_key).await, "O36");
    assert!(obs.info["readonly"] == true && obs.info["cwd"] == "", "O37");
    startup_ok(obs.connect_upstream("auto", None, None).await, "O38");
    let cwd = env.startup_cwd();
    let obs_hello = send_hello(&mut obs, 1, &cwd).await;
    assert!(obs_hello["ok"] == true, "O39");
    assert!(
        obs_hello["result"]["readonly"] == true && obs_hello["result"]["cwd"] == "",
        "O40"
    );

    let list = rpc(
        &mut obs,
        serde_json::json!({"id": 2, "op": "list_sessions"}),
    )
    .await;
    assert!(list["ok"] == true, "O41");
    let create = serde_json::json!({"id": 3, "op": "create_session", "cwd": cwd});
    let refused = rpc(&mut obs, create).await;
    assert!(
        refused["ok"] == false && refused["code"] == ref_proto::ERR_READ_ONLY,
        "O42"
    );

    let second = env.run(&["--no-open"]);
    assert!(second.status.success(), "O43");
    let second_out = String::from_utf8_lossy(&second.stdout);
    assert!(second_out.contains("already running on port"), "O44");
    assert_dual_urls(&second_out, &login_token, &obs_key);
    env.direct_instance(&mut backend.0, port, -1);
    drop(obs);
    retire(env, web, backend, port).await;
}

#[tokio::test]
async fn explicit_server_with_observer_token_auto_creates_observer_key_and_prints_both_urls() {
    let env = Env::new("obs-auto-explicit");
    let upstream = fake_upstream().await;
    let url = format!("ws://{LOOPBACK}:{}/", upstream.port);
    let web = env
        .start(&[
            "--server",
            &url,
            "--token",
            FULL_TOKEN,
            "--observer-token",
            OBSERVER_TOKEN,
        ])
        .await;

    let obs_key = std::fs::read_to_string(env.state_dir().join("web/observer-token")).unwrap();
    assert_dual_urls(&web.stdout(), &web.key, &obs_key);

    let mut obs = Channel::sign_in_only(web.ws().await, &obs_key)
        .await
        .unwrap();
    assert_eq!(obs.info["readonly"], true);
    assert_eq!(obs.info["cwd"], "");
    obs.connect_upstream("cli_default", None, None)
        .await
        .unwrap();
    assert_eq!(
        upstream.handshake_query.borrow().as_deref(),
        Some(format!("token={OBSERVER_TOKEN}").as_str())
    );
}

#[tokio::test]
async fn explicit_server_without_observer_token_omits_observer_key_and_readonly_url() {
    let env = Env::new("obs-explicit-disabled");
    let upstream = fake_upstream().await;
    let url = format!("ws://{LOOPBACK}:{}/", upstream.port);
    let web = env.start(&["--server", &url, "--token", FULL_TOKEN]).await;

    assert!(!env.state_dir().join("web/observer-token").exists());
    assert!(!web.stdout().contains("read-only:"), "{}", web.stdout());
}

#[tokio::test]
async fn mock_mode_auto_creates_observer_key_and_prints_both_urls() {
    require_ref_server();
    let env = Env::new("obs-auto-mock");
    let web = env.start(&["--mock"]).await;

    let obs_key = std::fs::read_to_string(env.state_dir().join("web/observer-token")).unwrap();
    assert_dual_urls(&web.stdout(), &web.key, &obs_key);

    let obs = Channel::sign_in_only(web.ws().await, &obs_key)
        .await
        .unwrap();
    assert_eq!(obs.info["readonly"], true);
}
