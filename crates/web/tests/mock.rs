//! ref-web against the real `ref-server --mock` and the real shared backend.

mod common;

use common::*;

const MARKER_SESSION: &str = "tab-one-marker";
#[cfg(target_os = "linux")]
const KEEPALIVE_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);

/// Sends Hello and returns the response and the live session names of the Sessions frame.
async fn hello(ws: &mut Channel) -> (serde_json::Value, Vec<String>) {
    let frame = format!(
        r#"{{"id":1,"op":"hello","client":"ref-web-test","version":{},"cwd":"/tmp"}}"#,
        ref_proto::PROTOCOL_VERSION
    );
    ws.send_text(&frame).await;
    let mut response = None;
    let mut sessions = None;
    while response.is_none() || sessions.is_none() {
        let frame: serde_json::Value = serde_json::from_str(&ws.next_text().await).unwrap();
        match frame["kind"].as_str() {
            Some("response") if frame["id"] == 1 => response = Some(frame),
            Some("sessions") => {
                let names = frame["sessions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s["name"].as_str().unwrap().to_string())
                    .collect();
                sessions = Some(names);
            }
            _ => {}
        }
    }
    (response.unwrap(), sessions.unwrap())
}

async fn create_session(ws: &mut Channel, name: &str) {
    let request = format!(r#"{{"id":2,"op":"create_session","cwd":"/tmp","name":"{name}"}}"#);
    ws.send_text(&request).await;
    loop {
        let frame: serde_json::Value = serde_json::from_str(&ws.next_text().await).unwrap();
        if frame["id"] == 2 {
            assert_eq!(frame["ok"], true, "{frame}");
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
#[tokio::test]
async fn without_an_explicit_server_ref_web_starts_the_backend_beside_it() {
    require_ref_server();
    let env = Env::new("auto");
    let mut web = env.start(&[]).await;
    assert!(
        !env.state_dir().join("instances").exists(),
        "startup must not spawn ref-server before connect_upstream"
    );
    let mut tab = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    assert!(
        !env.state_dir().join("instances").exists(),
        "frame 0 must not spawn ref-server before connect_upstream"
    );
    tab.connect_upstream("auto", None, None).await.unwrap();
    let (response, _) = hello(&mut tab).await;
    assert_eq!(response["ok"], true, "{response}");
    create_session(&mut tab, MARKER_SESSION).await;
    // The shared backend announces itself in the state directory (ours is private).
    let backend = backend_pid(&env);
    // Dropping the only browser tab keeps ref-server alive via ref-web's keepalive.
    drop(tab);
    tokio::time::sleep(KEEPALIVE_SETTLE).await;
    assert!(
        !process_gone(backend),
        "ref-server must stay alive while ref-web is alive"
    );

    // A second tab connects to the same backend and finds the session still running.
    let mut second_tab = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    second_tab
        .connect_upstream("auto", None, None)
        .await
        .unwrap();
    let (response, sessions) = hello(&mut second_tab).await;
    assert_eq!(response["ok"], true, "{response}");
    assert_eq!(backend_pid(&env), backend);
    assert!(sessions.iter().any(|n| n == MARKER_SESSION), "{sessions:?}");
    drop(second_tab);

    // Stopping ref-web closes the keepalive connection so ref-server exits too.
    assert!(ref_sys::terminate(web.pid()));
    let status = web.wait_exit().await;
    assert!(status.success(), "{status}");
    wait_until("the backend to exit", || process_gone(backend)).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn ref_web_keeps_an_already_running_backend_alive_when_other_frontends_leave() {
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::Message;

    require_ref_server();
    let env = Env::new("keepalive-existing");
    let port = free_port();
    let _backend_guard = spawn_shared_backend(&env, port);
    wait_until("the shared backend to announce itself", || {
        backend_instance(&env).is_some()
    })
    .await;
    let info = backend_instance(&env).unwrap();
    let backend = info.pid;

    let endpoint = ref_client::Endpoint {
        url: format!("ws://{LOOPBACK}:{}/", info.port),
        token: Some(info.token.clone()),
    };
    let mut gui_ws = ref_client::connect(&endpoint, STEP_TIMEOUT).await.unwrap();
    let hello_frame = ref_proto::ClientFrame {
        id: Some(1),
        req: ref_proto::Request::Hello {
            client: "ref-gui-test".into(),
            version: ref_proto::PROTOCOL_VERSION,
            cwd: "/tmp".into(),
            token: Some(info.token),
            notify: Vec::new(),
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        },
    };
    gui_ws
        .send(Message::text(serde_json::to_string(&hello_frame).unwrap()))
        .await
        .unwrap();
    loop {
        let Some(Ok(Message::Text(txt))) = gui_ws.next().await else {
            panic!("backend closed during test hello");
        };
        if let Ok(ref_proto::ServerFrame::Response { id: 1, ok, .. }) =
            serde_json::from_str::<ref_proto::ServerFrame>(txt.as_str())
        {
            assert!(ok);
            break;
        }
    }

    // Start ref-web without opening any browser tab; it attaches to the existing backend.
    let mut web = env.start(&[]).await;
    let _ = gui_ws.close(None).await;
    drop(gui_ws);
    tokio::time::sleep(KEEPALIVE_SETTLE).await;
    assert!(
        !process_gone(backend),
        "ref-web must keep pre-existing ref-server alive after other frontends leave"
    );

    assert!(ref_sys::terminate(web.pid()));
    let status = web.wait_exit().await;
    assert!(status.success(), "{status}");
    wait_until("the backend to exit", || process_gone(backend)).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stopping_the_backend_does_not_respawn_it_from_keepalive() {
    require_ref_server();
    let env = Env::new("keepalive-no-respawn");
    let web = env.start(&[]).await;
    let mut tab = Channel::sign_in_only(web.ws().await, &web.key)
        .await
        .unwrap();
    tab.connect_upstream("auto", None, None).await.unwrap();
    let (response, _) = hello(&mut tab).await;
    assert_eq!(response["ok"], true, "{response}");
    let backend = backend_pid(&env);
    drop(tab);
    tokio::time::sleep(KEEPALIVE_SETTLE).await;
    assert!(!process_gone(backend));

    assert!(ref_sys::terminate(backend));
    wait_until("the backend to exit", || process_gone(backend)).await;
    tokio::time::sleep(KEEPALIVE_SETTLE).await;
    assert!(
        live_backend_pids(&env).is_empty(),
        "keepalive must not respawn ref-server after backend stops"
    );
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
    std::fs::create_dir_all(env.tmp_dir()).unwrap();
    let web = std::path::PathBuf::from(env!("CARGO_BIN_EXE_ref-web"));
    let server = web.with_file_name(format!("ref-server{}", std::env::consts::EXE_SUFFIX));
    let child = std::process::Command::new(server)
        .args(["--port", &port.to_string(), "--idle-timeout", "0"])
        .env("TMPDIR", env.tmp_dir())
        .env("REF_STATE_DIR", env.state_dir())
        .env("REF_DATA_DIR", env.dir.join("data"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    ChildGuard(child)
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
    let Ok(rd) = std::fs::read_dir(env.state_dir().join("instances")) else {
        return Vec::new();
    };
    rd.flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .filter_map(|raw| serde_json::from_str::<ref_proto::InstanceInfo>(&raw).ok())
        .filter(|info| !process_gone(info.pid))
        .map(|info| info.pid)
        .collect()
}

/// The pid in the one instance file of the private state directory.
#[cfg(target_os = "linux")]
fn backend_pid(env: &Env) -> u32 {
    let pids = live_backend_pids(env);
    assert_eq!(pids.len(), 1, "{pids:?}");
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
