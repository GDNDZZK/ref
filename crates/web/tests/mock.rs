//! ref-web against the real `ref-server --mock` and the real shared backend.

mod common;

use common::*;

const MARKER_SESSION: &str = "tab-one-marker";
#[cfg(target_os = "linux")]
const KEEPALIVE_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// Sends Hello and returns the response and the live session names of the Sessions frame.
async fn hello(ws: &mut Channel) -> (serde_json::Value, Vec<String>) {
    hello_at(ws, "/tmp").await
}

async fn hello_at(ws: &mut Channel, cwd: &str) -> (serde_json::Value, Vec<String>) {
    let frame = serde_json::json!({
        "id": 1, "op": "hello", "client": "ref-web-test",
        "version": ref_proto::PROTOCOL_VERSION, "cwd": cwd,
    });
    ws.send_text(&frame.to_string()).await;
    let mut response = None;
    let mut sessions = None;
    while response.is_none() || sessions.is_none() {
        let frame: serde_json::Value =
            startup_ok(serde_json::from_str(&ws.next_text().await), "M01");
        match frame["kind"].as_str() {
            Some("response") => {
                assert!(frame["id"] == 1 && response.is_none(), "M02");
                response = Some(frame);
            }
            Some("sessions") => {
                let names = frame["sessions"]
                    .as_array()
                    .expect("M03")
                    .iter()
                    .map(|s| s["name"].as_str().expect("M04").to_string())
                    .collect();
                sessions = Some(names);
            }
            _ => {}
        }
    }
    (response.expect("M05"), sessions.expect("M06"))
}

async fn create_session(ws: &mut Channel, name: &str) {
    create_session_at(ws, name, "/tmp").await;
}

async fn create_session_at(ws: &mut Channel, name: &str, cwd: &str) {
    let request = serde_json::json!({"id": 2, "op": "create_session", "cwd": cwd, "name": name});
    ws.send_text(&request.to_string()).await;
    loop {
        let frame: serde_json::Value =
            startup_ok(serde_json::from_str(&ws.next_text().await), "M07");
        if frame["kind"] == "response" {
            assert!(frame["id"] == 2 && frame["ok"] == true, "M08");
            return;
        }
    }
}

#[tokio::test]
async fn mock_mode_serves_tabs_from_a_private_backend() {
    require_ref_server();
    let env = Env::new("mock");
    let web = env.start(&["--mock"]).await;
    let mut ws = web.channel().await;
    assert_eq!(ws.info["mock"], true, "frame 0 says so");
    assert_eq!(ws.info["cli_server"], false);
    assert_eq!(ws.info["channel_control"], true);
    let (response, _) = hello(&mut ws).await;
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(response["result"]["protocol"], ref_proto::PROTOCOL_VERSION);
    // Nothing is registered for other frontends to find.
    assert!(!env.state_dir().join("instances").exists());
}

#[tokio::test]
async fn mock_mode_honors_auto_connect_upstream_without_spawning_shared_backend() {
    require_ref_server();
    let env = Env::new("mock-auto");
    let web = env.start(&["--mock"]).await;
    let mut tab = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    assert_eq!(tab.info["mock"], true);
    assert_eq!(tab.info["cli_server"], false);
    tab.connect_upstream("auto", None, None).await.unwrap();
    let (response, _) = hello(&mut tab).await;
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(response["result"]["protocol"], ref_proto::PROTOCOL_VERSION);
    assert!(!env.state_dir().join("instances").exists());
}
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_mock_that_exited_is_started_again_for_the_next_tab() {
    require_ref_server();
    let env = Env::new("mock-restart");
    let web = env.start(&["--mock"]).await;

    let mut first_tab = web.channel().await;
    hello(&mut first_tab).await;
    create_session(&mut first_tab, MARKER_SESSION).await;
    let first_mock = child_pids(web.pid());
    assert_eq!(
        first_mock.len(),
        1,
        "ref-web started one mock: {first_mock:?}"
    );

    // The mock exits when its last client leaves.
    drop(first_tab);
    wait_until("the first mock to exit", || process_gone(first_mock[0])).await;

    let mut second_tab = web.channel().await;
    let (response, sessions) = hello(&mut second_tab).await;
    assert_eq!(response["ok"], true, "{response}");
    assert!(
        !sessions.iter().any(|n| n == MARKER_SESSION),
        "{sessions:?}"
    );
    let second_mock: Vec<u32> = child_pids(web.pid())
        .into_iter()
        .filter(|pid| !process_gone(*pid))
        .collect();
    assert_eq!(second_mock.len(), 1, "{second_mock:?}");
    assert_ne!(second_mock[0], first_mock[0], "a new mock process");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_mock_does_not_outlive_ref_web() {
    require_ref_server();
    let env = Env::new("mock-orphan");
    let mut web = env.start(&["--mock"]).await;
    let mut tab = web.channel().await;
    hello(&mut tab).await;
    let mock = child_pids(web.pid());
    assert_eq!(mock.len(), 1, "{mock:?}");

    // SIGKILL leaves no chance to stop the child: it notices that its stdin closed.
    web.kill_hard();
    wait_until("the mock to exit", || process_gone(mock[0])).await;
}

#[cfg(target_os = "linux")]
async fn first_auto_tab(env: &mut Env, web: &mut Web, marker: bool) -> (Channel, u32) {
    env.check_cold(web); // neither startup nor frame 0 may create instances or start a child
    let mut tab = startup_ok(Channel::sign_in_only(web.ws().await, &web.key).await, "M09");
    env.check_cold(web);
    let cwd = env.startup_cwd();
    let until = tokio::time::Instant::now() + STEP_TIMEOUT;
    let backend = startup_step(until, async {
        startup_ok(tab.connect_upstream("auto", None, None).await, "M10");
        let (response, _) = hello_at(&mut tab, &cwd).await;
        assert!(response["ok"] == true, "M11");
        let info = env.startup_instance(None, Some(web.pid()), 0);
        match_hello(&response["result"], &info);
        if marker {
            create_session_at(&mut tab, MARKER_SESSION, &cwd).await;
        }
        let backend = backend_pid(env);
        assert!(backend == info.pid, "M12");
        let first_id = if marker { 3 } else { 2 };
        env.prove_startup(StatusPeer::Tab(&mut tab), first_id, until)
            .await;
        env.check_web(web, Some(backend));
        backend
    })
    .await;
    (tab, backend)
}

#[cfg(target_os = "linux")]
async fn wait_auto_exit(backend: u32) {
    // Web (or the outer supervisor), not this test, must reap the detached child.
    wait_until("M13", || {
        process_gone(backend)
            && matches!(
                std::fs::metadata(format!("/proc/{backend}")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            )
    })
    .await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn without_an_explicit_server_ref_web_starts_the_backend_beside_it() {
    require_ref_server();
    let mut env = Env::for_startup("auto", StartupRoute::Auto).await;
    let mut web = env.start(&[]).await;
    let (tab, backend) = first_auto_tab(&mut env, &mut web, true).await;
    // Dropping the only browser tab keeps ref-server alive via ref-web's keepalive.
    drop(tab);
    tokio::time::sleep(KEEPALIVE_SETTLE).await;
    assert!(!process_gone(backend), "M14");
    env.check_web(&mut web, Some(backend));
    env.startup_instance(None, Some(web.pid()), 0);

    // A second tab connects to the same backend and finds the session still running.
    let mut second_tab = startup_ok(Channel::sign_in_only(web.ws().await, &web.key).await, "M15");
    startup_ok(second_tab.connect_upstream("auto", None, None).await, "M16");
    let (response, sessions) = hello_at(&mut second_tab, &env.startup_cwd()).await;
    assert!(response["ok"] == true, "M17");
    assert!(backend_pid(&env) == backend, "M18");
    let info = env.startup_instance(None, Some(web.pid()), 0);
    match_hello(&response["result"], &info);
    assert!(sessions.iter().any(|n| n == MARKER_SESSION), "M19");
    drop(second_tab);

    // Stopping ref-web closes the keepalive connection so ref-server exits too.
    env.check_web(&mut web, Some(backend));
    startup_exit(async {
        assert!(ref_sys::terminate(web.pid()), "M20");
        assert!(web.wait_exit().await.success(), "M21");
    })
    .await;
    drop(web);
    startup_exit(wait_auto_exit(backend)).await;
    env.finish_startup();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn ref_web_keeps_an_already_running_backend_alive_when_other_frontends_leave() {
    require_ref_server();
    let mut env = Env::for_startup("keepalive-existing", StartupRoute::Direct).await;
    let port = free_port();
    let until = tokio::time::Instant::now() + STEP_TIMEOUT;
    let mut guard = spawn_shared_backend(&env, port);
    let backend = guard.0.id();
    let mut gui_ws = startup_step(until, async {
        wait_until("M22", || backend_instance(&env).is_some()).await;
        let info = env.direct_instance(&mut guard.0, port, 0);
        let endpoint = ref_client::Endpoint {
            url: format!("ws://{LOOPBACK}:{}/", info.port),
            token: Some(info.token.clone()),
        };
        let mut gui_ws = startup_ok(ref_client::connect(&endpoint, STEP_TIMEOUT).await, "M23");
        let mut peer = StatusPeer::Direct(&mut gui_ws);
        let hello = ref_proto::Request::Hello {
            client: "ref-gui-test".into(),
            version: ref_proto::PROTOCOL_VERSION,
            cwd: env.startup_cwd(),
            token: Some(info.token.clone()),
            notify: Vec::new(),
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        };
        match_hello(&peer.request(1, hello).await, &info);
        env.prove_startup(peer, 2, until).await;
        gui_ws
    })
    .await;

    // Start ref-web without opening any browser tab; it attaches to the existing backend.
    let mut web = env.start(&[]).await;
    env.check_web(&mut web, None);
    startup_ok(gui_ws.close(None).await, "M24");
    drop(gui_ws);
    tokio::time::sleep(KEEPALIVE_SETTLE).await;
    assert!(!process_gone(backend), "M25");
    env.direct_instance(&mut guard.0, port, 0);
    env.check_web(&mut web, None);

    startup_exit(async {
        assert!(ref_sys::terminate(web.pid()), "M26");
        assert!(web.wait_exit().await.success(), "M27");
    })
    .await;
    drop(web);
    startup_exit(wait_direct(&mut guard.0)).await;
    assert!(process_gone(backend), "M28");
    drop(guard);
    env.finish_startup();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stopping_the_backend_does_not_respawn_it_from_keepalive() {
    require_ref_server();
    let mut env = Env::for_startup("keepalive-no-respawn", StartupRoute::Auto).await;
    let mut web = env.start(&[]).await;
    let (tab, backend) = first_auto_tab(&mut env, &mut web, false).await;
    drop(tab);
    tokio::time::sleep(KEEPALIVE_SETTLE).await;
    assert!(!process_gone(backend), "M29");

    env.check_web(&mut web, Some(backend));
    let same = env.startup_instance(None, Some(web.pid()), 0);
    startup_exit(async {
        assert!(same.pid == backend && ref_sys::terminate(backend), "M30");
        wait_auto_exit(backend).await;
    })
    .await;
    env.check_backend_retired();
    env.check_web(&mut web, None);
    tokio::time::sleep(KEEPALIVE_SETTLE).await;
    assert!(live_backend_pids(&env).is_empty(), "M31");
    env.check_backend_retired();
    env.check_web(&mut web, None);
    startup_exit(async {
        assert!(ref_sys::terminate(web.pid()), "M32");
        assert!(web.wait_exit().await.success(), "M33");
    })
    .await;
    drop(web);
    env.finish_startup();
}

#[cfg(target_os = "linux")]
struct ChildGuard(std::process::Child);

#[cfg(target_os = "linux")]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
fn spawn_shared_backend(env: &Env, port: u16) -> ChildGuard {
    let web = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ref-web"));
    let server = web.with_file_name(format!("ref-server{}", std::env::consts::EXE_SUFFIX));
    let mut command = std::process::Command::new(server);
    env.scope_startup(&mut command, true);
    let child = command
        .args(["--port", &port.to_string(), "--idle-timeout", "0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    ChildGuard(startup_ok(child, "M34"))
}

#[cfg(target_os = "linux")]
fn backend_instance(env: &Env) -> Option<ref_proto::InstanceInfo> {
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
            && !process_gone(info.pid)
        {
            return Some(info);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn live_backend_pids(env: &Env) -> Vec<u32> {
    let rd = startup_ok(std::fs::read_dir(env.state_dir().join("instances")), "M35");
    rd.map(|entry| startup_ok(entry, "M36").path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .map(|path| startup_ok(std::fs::read(path), "M37"))
        .map(|raw| {
            startup_ok(
                serde_json::from_slice::<ref_proto::InstanceInfo>(&raw),
                "M38",
            )
        })
        .inspect(|info| assert!(!process_gone(info.pid), "M39"))
        .map(|info| info.pid)
        .collect()
}

/// The pid in the one instance file of the private state directory.
#[cfg(target_os = "linux")]
fn backend_pid(env: &Env) -> u32 {
    let pids = live_backend_pids(env);
    assert!(pids.len() == 1, "M40");
    pids[0]
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_ref_web_stops_the_mock_and_removes_its_directory() {
    require_ref_server();
    let env = Env::new("mock-cleanup");
    let mut web = env.start(&["--mock"]).await;
    let mut tab = web.channel().await;
    hello(&mut tab).await;
    let mock_dirs = |env: &Env| {
        std::fs::read_dir(env.tmp_dir())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("ref-mock-")
            })
            .count()
    };
    assert_eq!(mock_dirs(&env), 1);

    assert!(ref_sys::terminate(web.pid()));
    let status = web.wait_exit().await;
    assert!(status.success(), "{status}");
    assert_eq!(
        mock_dirs(&env),
        0,
        "the mock removed its temporary directory"
    );
}
