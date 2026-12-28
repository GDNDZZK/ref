mod common;

use common::*;
use futures_util::{SinkExt, StreamExt};
use ref_proto::{
    ClientFrame, ERR_READ_ONLY, ImageData, MessageSource, NotifyKind, Request, ServerFrame,
    SessionEvent, ToastLevel,
};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const FULL_TOKEN: &str = "full-secret";
const OBSERVER_TOKEN: &str = "observer-secret";
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";

async fn start_server(idle_timeout: i64) -> (ref_server::Running, String, std::path::PathBuf) {
    let m = mock(Arc::new(|_, _| Reply::Text("pong".into()))).await;
    let cfg = config(&m.url);
    let dir = temp_dir("observer");
    let mut opts = hub_options(cfg, &dir);
    opts.idle_timeout = idle_timeout;
    let (auth, _) = ref_server::ws::resolve_hosts(&["127.0.0.1".into()], FULL_TOKEN.into());
    let auth = auth.with_observer_token(Some(OBSERVER_TOKEN.into()));
    let running = ref_server::start(opts, "127.0.0.1", 0, auth).await.unwrap();
    let url = format!("ws://127.0.0.1:{}/", running.addr.port());
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::mem::forget(m);
    (running, url, work)
}

async fn send(ws: &mut Ws, id: u64, req: Request) {
    let text = serde_json::to_string(&ClientFrame { id: Some(id), req }).unwrap();
    ws.send(WsMsg::text(text)).await.unwrap();
}

async fn response_coded(
    ws: &mut Ws,
    id: u64,
    other: &mut Vec<ServerFrame>,
) -> (bool, Value, Option<String>, Option<String>) {
    let fut = async {
        while let Some(m) = ws.next().await {
            let Ok(WsMsg::Text(t)) = m else {
                continue;
            };
            let f: ServerFrame = serde_json::from_str(&t).unwrap();
            match f {
                ServerFrame::Response {
                    id: rid,
                    ok,
                    result,
                    error,
                    code,
                } if rid == id => return (ok, result, error, code),
                frame => other.push(frame),
            }
        }
        panic!("socket closed before response {id}");
    };
    tokio::time::timeout(TIMEOUT, fut)
        .await
        .expect("response timeout")
}

fn hello_req(cwd: &std::path::Path, token: Option<&str>, notify: Vec<NotifyKind>) -> Request {
    Request::Hello {
        client: "test".into(),
        version: ref_proto::PROTOCOL_VERSION,
        cwd: cwd.to_string_lossy().into(),
        token: token.map(str::to_string),
        notify,
        client_pid: None,
        relaunch_args: None,
        client_cwd: None,
    }
}

#[tokio::test]
async fn observer_cannot_trigger_preview() {
    let (running, url, dir) = start_server(-1).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    send(&mut ws, 1, hello_req(&dir, Some(OBSERVER_TOKEN), vec![])).await;
    assert!(response_coded(&mut ws, 1, &mut vec![]).await.0);
    let req = Request::GetImage {
        session_id: "not-live".into(),
        image_id: format!("message:m0:{}", "a".repeat(64)),
    };
    send(&mut ws, 2, req).await;
    let (ok, _, _, code) = response_coded(&mut ws, 2, &mut vec![]).await;
    assert!(!ok);
    assert_eq!(code.as_deref(), Some(ERR_READ_ONLY));
    running.hub.shutdown.cancel();
    running.task.await.unwrap();
}

#[tokio::test]
async fn observer_cannot_preview_config_reset() {
    let (running, url, dir) = start_server(-1).await;
    let (mut old, _) = tokio_tungstenite::connect_async(url.as_str()).await.unwrap();
    let mut hello = hello_req(&dir, Some(FULL_TOKEN), vec![]);
    if let Request::Hello { version, .. } = &mut hello {
        *version = 7;
    }
    send(&mut old, 1, hello).await;
    let (ok, _, _, code) = response_coded(&mut old, 1, &mut vec![]).await;
    assert!(!ok);
    assert_eq!(code.as_deref(), Some(ref_proto::ERR_PROTOCOL_MISMATCH));

    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    send(&mut ws, 1, hello_req(&dir, Some(OBSERVER_TOKEN), vec![])).await;
    assert!(response_coded(&mut ws, 1, &mut vec![]).await.0);
    for req in [
        Request::GetConfigFiles {
            file: None,
            cwd: None,
        },
        Request::PreviewConfigReset {
            file: "ref.json".into(),
            expected_revision: "test".into(),
            content: "{}".into(),
            release_ids: vec![],
            target: ref_proto::ResetTarget::All,
        },
    ] {
        send(&mut ws, 2, req).await;
        let (ok, _, _, code) = response_coded(&mut ws, 2, &mut vec![]).await;
        assert!(!ok);
        assert_eq!(code.as_deref(), Some(ERR_READ_ONLY));
    }
    running.hub.shutdown.cancel();
    running.task.await.unwrap();
}

#[tokio::test]
async fn auth_classifies_full_observer_invalid_and_prevents_escalation() {
    let (_r, url, work) = start_server(-1).await;

    // Invalid query token rejected before upgrade.
    assert!(
        tokio_tungstenite::connect_async(format!("{url}?token=wrong"))
            .await
            .is_err()
    );

    // Invalid Hello token rejected.
    let (mut bad_ws, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
    send(&mut bad_ws, 1, hello_req(&work, Some("wrong"), vec![])).await;
    let (ok, _, _, _) = response_coded(&mut bad_ws, 1, &mut Vec::new()).await;
    assert!(!ok);

    // Full token via query -> readonly absent, cwd populated.
    let (mut full_ws, _) = tokio_tungstenite::connect_async(format!("{url}?token={FULL_TOKEN}"))
        .await
        .unwrap();
    send(&mut full_ws, 1, hello_req(&work, None, vec![])).await;
    let (ok, res, err, _) = response_coded(&mut full_ws, 1, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    assert!(res.get("readonly").is_none());
    assert_eq!(res["cwd"], work.to_string_lossy().as_ref());

    // Observer token via Hello.token -> readonly: true, cwd: "", instance: null.
    let (mut obs_hello_ws, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
    send(
        &mut obs_hello_ws,
        1,
        hello_req(&work, Some(OBSERVER_TOKEN), vec![NotifyKind::TurnDone]),
    )
    .await;
    let (ok, res, err, _) = response_coded(&mut obs_hello_ws, 1, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    assert_eq!(res["readonly"], true);
    assert_eq!(res["cwd"], "");
    assert_eq!(res["instance"], Value::Null);

    // Observer token via ?token= MUST NOT escalate even if Hello.token presents FULL_TOKEN!
    let (mut obs_query_ws, _) =
        tokio_tungstenite::connect_async(format!("{url}?token={OBSERVER_TOKEN}"))
            .await
            .unwrap();
    send(
        &mut obs_query_ws,
        1,
        hello_req(&work, Some(FULL_TOKEN), vec![NotifyKind::TurnDone]),
    )
    .await;
    let (ok, res, err, _) = response_coded(&mut obs_query_ws, 1, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    assert_eq!(res["readonly"], true);
    assert_eq!(res["cwd"], "");
    assert_eq!(res["instance"], Value::Null);

    // Verify privilege escalation actually failed by calling CreateSession.
    send(
        &mut obs_query_ws,
        2,
        Request::CreateSession {
            cwd: work.to_string_lossy().into(),
            agent: None,
            model: None,
            name: None,
            goal: None,
        },
    )
    .await;
    let (ok, _, _, code) = response_coded(&mut obs_query_ws, 2, &mut Vec::new()).await;
    assert!(!ok);
    assert_eq!(code.as_deref(), Some(ERR_READ_ONLY));
}

#[tokio::test]
async fn observer_enforces_strict_allowlist_and_live_only_attach_messages_image() {
    let (r, url, work) = start_server(-1).await;

    // Owner creates a live session with an image message and a closed history session with an image.
    let (mut owner, _) = tokio_tungstenite::connect_async(format!("{url}?token={FULL_TOKEN}"))
        .await
        .unwrap();
    send(&mut owner, 1, hello_req(&work, None, vec![])).await;
    assert!(response_coded(&mut owner, 1, &mut Vec::new()).await.0);

    let live_s = session(&r.hub, &work, "live-obs", BUILD).await;
    let img_msg = ref_server::session::user_message(
        MessageSource::Human,
        "look at image".into(),
        vec![ImageData::new("image/png", PNG_BASE64)],
    );
    let live_img_id = ref_proto::image_id(&img_msg.id, 1, 0);
    {
        let mut st = live_s.lock();
        st.messages.push(img_msg);
    }
    ref_server::ops::persist(&r.hub, &live_s);

    let closed_s = session(&r.hub, &work, "closed-obs", BUILD).await;
    let closed_id = closed_s.id.clone();
    let closed_msg = ref_server::session::user_message(
        MessageSource::Human,
        "closed image".into(),
        vec![ImageData::new("image/png", PNG_BASE64)],
    );
    let closed_img_id = ref_proto::image_id(&closed_msg.id, 1, 0);
    {
        let mut st = closed_s.lock();
        st.messages.push(closed_msg);
    }
    ref_server::ops::close_session(&r.hub, &closed_s).await;
    assert!(r.hub.session(&closed_id).is_none());

    // Connect observer.
    let (mut obs, _) = tokio_tungstenite::connect_async(format!("{url}?token={OBSERVER_TOKEN}"))
        .await
        .unwrap();
    send(&mut obs, 1, hello_req(&work, None, vec![])).await;
    assert!(response_coded(&mut obs, 1, &mut Vec::new()).await.0);

    // Allowed ops: Ping, ListSessions, WatchAll, Attach(live), Messages(live), GetImage(live), Detach.
    send(&mut obs, 2, Request::Ping).await;
    assert!(response_coded(&mut obs, 2, &mut Vec::new()).await.0);

    send(&mut obs, 3, Request::ListSessions).await;
    let (ok, res, _, _) = response_coded(&mut obs, 3, &mut Vec::new()).await;
    assert!(ok);
    assert_eq!(res["sessions"].as_array().unwrap().len(), 1);

    send(&mut obs, 4, Request::WatchAll { enabled: true }).await;
    assert!(response_coded(&mut obs, 4, &mut Vec::new()).await.0);

    // Even when observer asks for foreground: true, server forces foreground=false and attached==0.
    send(
        &mut obs,
        5,
        Request::Attach {
            session_id: live_s.id.clone(),
            foreground: true,
            limit: None,
            goal: None,
        },
    )
    .await;
    let (ok, res, err, _) = response_coded(&mut obs, 5, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    assert_eq!(res["snapshot"]["info"]["attached"], 0);
    assert_eq!(live_s.info().attached, 0);

    send(
        &mut obs,
        6,
        Request::Messages {
            session_id: live_s.id.clone(),
            before: None,
            start_seq: Some(0),
            end_seq: Some(10),
            limit: Some(10),
        },
    )
    .await;
    let (ok, res, err, _) = response_coded(&mut obs, 6, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    assert_eq!(res["messages"].as_array().unwrap().len(), 1);

    send(
        &mut obs,
        7,
        Request::GetImage {
            session_id: live_s.id.clone(),
            image_id: live_img_id,
        },
    )
    .await;
    let (ok, res, err, _) = response_coded(&mut obs, 7, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    assert_eq!(res["image"]["data"], PNG_BASE64);

    // Live events stream to observer.
    prompt(&r.hub, &live_s, "hello from owner");
    wait_idle(&live_s).await;
    send(&mut obs, 8, Request::Ping).await;
    let mut streamed = Vec::new();
    assert!(response_coded(&mut obs, 8, &mut streamed).await.0);
    assert!(
        streamed.iter().any(|f| matches!(
            f,
            ServerFrame::Event {
                session_id,
                event: SessionEvent::Message { .. }
            } if session_id == &live_s.id
        )),
        "observer did not receive live session events: {streamed:?}"
    );

    send(
        &mut obs,
        9,
        Request::Detach {
            session_id: live_s.id.clone(),
        },
    )
    .await;
    assert!(response_coded(&mut obs, 9, &mut Vec::new()).await.0);
    assert_eq!(live_s.info().attached, 0);

    // Closed history session MUST NOT be loadable via Attach, Messages, or GetImage.
    send(
        &mut obs,
        10,
        Request::Attach {
            session_id: closed_id.clone(),
            foreground: false,
            limit: None,
            goal: None,
        },
    )
    .await;
    assert!(!response_coded(&mut obs, 10, &mut Vec::new()).await.0);
    assert!(r.hub.session(&closed_id).is_none());

    send(
        &mut obs,
        11,
        Request::Messages {
            session_id: closed_id.clone(),
            before: None,
            start_seq: Some(0),
            end_seq: Some(10),
            limit: Some(10),
        },
    )
    .await;
    assert!(!response_coded(&mut obs, 11, &mut Vec::new()).await.0);

    send(
        &mut obs,
        12,
        Request::GetImage {
            session_id: closed_id.clone(),
            image_id: closed_img_id,
        },
    )
    .await;
    assert!(!response_coded(&mut obs, 12, &mut Vec::new()).await.0);

    // Forbidden RPCs all fail with ERR_READ_ONLY.
    let forbidden = vec![
        Request::Prompt {
            session_id: live_s.id.clone(),
            text: "hi".into(),
            images: vec![],
        },
        Request::Abort {
            session_id: live_s.id.clone(),
        },
        Request::Shell {
            session_id: live_s.id.clone(),
            command: "echo hi".into(),
        },
        Request::CreateSession {
            cwd: work.to_string_lossy().into(),
            agent: None,
            model: None,
            name: None,
            goal: None,
        },
        Request::Close {
            session_id: live_s.id.clone(),
        },
        Request::Delete {
            session_id: live_s.id.clone(),
        },
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: None,
        },
        Request::GetConfig { cwd: None },
        Request::ListDirs {
            path: ".".into(),
            cwd: None,
            include_files: false,
        },
        Request::ListFiles {
            cwd: work.to_string_lossy().into(),
            query: "".into(),
            limit: None,
        },
        Request::ListBinaries {
            query: "".into(),
            limit: None,
        },
        Request::CompleteShell {
            cwd: work.to_string_lossy().into(),
            line: "git".into(),
            cursor: None,
            limit: None,
        },
        Request::SetNotify {
            kinds: vec![NotifyKind::TurnDone],
        },
        Request::SetFocus {
            focused: true,
            sessions: vec![live_s.id.clone()],
        },
        Request::ListGroups,
        Request::GetUpdateStatus,
        Request::CheckUpdate {
            force: None,
            include_prerelease: None,
        },
        Request::ApplyUpdate {
            tag: None,
            include_prerelease: None,
        },
        Request::Shutdown,
    ];
    for (idx, req) in forbidden.into_iter().enumerate() {
        let id = 100 + idx as u64;
        send(&mut obs, id, req).await;
        let (ok, _, _, code) = response_coded(&mut obs, id, &mut Vec::new()).await;
        assert!(!ok, "request {id} should have been rejected");
        assert_eq!(code.as_deref(), Some(ERR_READ_ONLY), "request {id}");
    }
    assert!(!r.hub.shutdown.is_cancelled());
}

#[tokio::test]
async fn observer_does_not_receive_non_observer_broadcasts_or_suppress_owner_notify() {
    let m = mock(Arc::new(|_, _| Reply::Text("done".into()))).await;
    let (hub, work) = hub(config(&m.url), "obs-broadcasts");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;

    let owner = hello_conn(&hub);
    owner.lock().notify.insert(NotifyKind::TurnDone);

    let observer = hello_conn(&hub);
    // Populate focused/shown via SetFocus before marking readonly so we can verify notify.rs
    // skips readonly connections and never lets an observer suppress owner Notify.
    ref_server::api::handle(
        &hub,
        &observer,
        Request::SetFocus {
            focused: true,
            sessions: vec![s.id.clone()],
        },
    )
    .await
    .unwrap();
    {
        let mut st = observer.lock();
        st.readonly = true;
        st.frontend = false;
        st.notify.insert(NotifyKind::TurnDone);
    }
    let set_focus_err = ref_server::api::handle(
        &hub,
        &observer,
        Request::SetFocus {
            focused: true,
            sessions: vec![s.id.clone()],
        },
    )
    .await
    .unwrap_err();
    assert_eq!(set_focus_err.code, Some(ERR_READ_ONLY));

    hub.toast(ToastLevel::Warn, "secret toast");
    let status = hub.update.status_for(true);
    hub.broadcast_update_status(&status);
    hub.broadcast_update_applying("0.1.0".into(), "0.2.0".into(), true);
    hub.broadcast_history_changed(None, Some(0));

    prompt(&hub, &s, "go");
    wait_idle(&s).await;

    let obs_frames = observer.out.drain();
    assert!(
        !obs_frames.iter().any(|f| matches!(
            f,
            ServerFrame::Toast { .. }
                | ServerFrame::ConfigChanged { .. }
                | ServerFrame::GroupsChanged { .. }
                | ServerFrame::HistoryChanged { .. }
                | ServerFrame::UpdateStatus { .. }
                | ServerFrame::UpdateApplying { .. }
                | ServerFrame::Notify { .. }
        )),
        "observer received restricted broadcast: {obs_frames:?}"
    );

    let owner_frames = owner.out.drain();
    assert!(
        owner_frames.iter().any(|f| matches!(
            f,
            ServerFrame::Notify {
                notify_kind: NotifyKind::TurnDone,
                ..
            }
        )),
        "owner notify was suppressed or missing: {owner_frames:?}"
    );
    assert!(
        owner_frames
            .iter()
            .any(|f| matches!(f, ServerFrame::Toast { .. })),
        "owner should still receive toast"
    );
}

#[tokio::test]
async fn observer_does_not_keep_server_alive_when_idle_timeout_is_zero() {
    let (r, url, work) = start_server(0).await;

    // Connecting only an observer does NOT arm or keep idle shutdown alive.
    let (mut obs, _) = tokio_tungstenite::connect_async(format!("{url}?token={OBSERVER_TOKEN}"))
        .await
        .unwrap();
    send(&mut obs, 1, hello_req(&work, None, vec![])).await;
    assert!(response_coded(&mut obs, 1, &mut Vec::new()).await.0);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!r.hub.shutdown.is_cancelled());

    // A full frontend connects, then disconnects while the observer is STILL connected.
    // Server must shut down immediately!
    let (mut full, _) = tokio_tungstenite::connect_async(format!("{url}?token={FULL_TOKEN}"))
        .await
        .unwrap();
    send(&mut full, 1, hello_req(&work, None, vec![])).await;
    assert!(response_coded(&mut full, 1, &mut Vec::new()).await.0);
    let _ = full.close(None).await;
    drop(full);

    let hub = r.hub.clone();
    wait_until(
        "shutdown with observer still connected",
        Duration::from_secs(5),
        move || hub.shutdown.is_cancelled(),
    )
    .await;
    drop(obs);
}

#[tokio::test]
async fn ref_server_binary_auto_creates_distinct_full_and_observer_tokens() {
    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    struct DirGuard(std::path::PathBuf);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let dir = temp_dir("bin-auto-tokens");
    let _dir_guard = DirGuard(dir.clone());
    let state_dir = dir.join("state");
    let data_dir = dir.join("data");
    let config_dir = dir.join("config");
    let tmp_dir = dir.join("tmp");
    let work = dir.join("work");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&tmp_dir).unwrap();
    std::fs::create_dir_all(&work).unwrap();

    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = ChildGuard(
        std::process::Command::new(env!("CARGO_BIN_EXE_ref-server"))
            .args(["--port", &port.to_string(), "--idle-timeout", "-1"])
            .env_remove("REF_OBSERVER_TOKEN")
            .env("REF_STATE_DIR", &state_dir)
            .env("REF_DATA_DIR", &data_dir)
            .env("XDG_CONFIG_HOME", &config_dir)
            .env("TMPDIR", &tmp_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );

    let inst_path = state_dir
        .join("instances")
        .join(format!("{}.json", child.0.id()));
    let deadline = std::time::Instant::now() + TIMEOUT;
    let info: ref_proto::InstanceInfo = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            panic!("ref-server exited early with {status}");
        }
        if let Ok(raw) = std::fs::read_to_string(&inst_path)
            && let Ok(info) = serde_json::from_str(&raw)
        {
            break info;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for instance file {}",
            inst_path.display()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let is_32_hex = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
    assert!(is_32_hex(&info.token), "unexpected token: {}", info.token);
    let obs = info
        .observer_token
        .as_deref()
        .expect("observer_token must be auto-created");
    assert!(is_32_hex(obs), "unexpected observer_token: {obs}");
    assert_ne!(obs, info.token);

    let url = format!("ws://127.0.0.1:{}/", info.port);
    let (mut full_ws, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
    send(&mut full_ws, 1, hello_req(&work, Some(&info.token), vec![])).await;
    let (ok, res, err, _) = response_coded(&mut full_ws, 1, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    assert!(res.get("readonly").is_none());

    let (mut obs_ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    send(&mut obs_ws, 1, hello_req(&work, Some(obs), vec![])).await;
    let (ok, res, err, _) = response_coded(&mut obs_ws, 1, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    assert_eq!(res["readonly"], true);
    assert_eq!(res["cwd"], "");

    send(
        &mut obs_ws,
        2,
        Request::CreateSession {
            cwd: work.to_string_lossy().into(),
            agent: None,
            model: None,
            name: None,
            goal: None,
        },
    )
    .await;
    let (ok, _, _, code) = response_coded(&mut obs_ws, 2, &mut Vec::new()).await;
    assert!(!ok);
    assert_eq!(code.as_deref(), Some(ERR_READ_ONLY));
}
