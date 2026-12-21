mod common;

use common::*;
use futures_util::{SinkExt, StreamExt};
use ref_proto::{ClientFrame, NotifyKind, Request, ServerFrame};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn send(ws: &mut Ws, id: u64, req: Request) {
    let t = serde_json::to_string(&ClientFrame { id: Some(id), req }).unwrap();
    ws.send(WsMsg::text(t)).await.unwrap();
}

/// Wait for the response with `id`, collecting other frames.
async fn response(
    ws: &mut Ws,
    id: u64,
    other: &mut Vec<ServerFrame>,
) -> (bool, Value, Option<String>) {
    let (ok, result, error, _) = response_coded(ws, id, other).await;
    (ok, result, error)
}

async fn response_coded(
    ws: &mut Ws,
    id: u64,
    other: &mut Vec<ServerFrame>,
) -> (bool, Value, Option<String>, Option<String>) {
    let fut = async {
        while let Some(m) = ws.next().await {
            let Ok(WsMsg::Text(t)) = m else { continue };
            let f: ServerFrame = serde_json::from_str(&t).unwrap();
            match f {
                ServerFrame::Response {
                    id: rid,
                    ok,
                    result,
                    error,
                    code,
                } if rid == id => return (ok, result, error, code),
                f => other.push(f),
            }
        }
        panic!("socket closed")
    };
    tokio::time::timeout(TIMEOUT, fut)
        .await
        .expect("response timeout")
}

async fn start(token: &str, idle: i64) -> (ref_server::Running, String, std::path::PathBuf) {
    let m = mock(Arc::new(|_, _| Reply::Text("pong".into()))).await;
    let cfg = config(&m.url);
    let dir = temp_dir("ws");
    let mut opts = hub_options(cfg, &dir);
    opts.idle_timeout = idle;
    let (auth, _) = ref_server::ws::resolve_hosts(&["127.0.0.1".into()], token.into());
    let r = ref_server::start(opts, "127.0.0.1", 0, auth).await.unwrap();
    let url = format!("ws://127.0.0.1:{}/", r.addr.port());
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    // Keep the mock alive for the duration of the test.
    std::mem::forget(m);
    (r, url, work)
}

#[tokio::test]
async fn ws_smoke() {
    let (r, url, work) = start("sekret", -1).await;
    // Wrong query token: rejected before upgrade.
    assert!(
        tokio_tungstenite::connect_async(format!("{url}?token=wrong"))
            .await
            .is_err()
    );

    // No query token but correct Hello token.
    let (mut ws, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
    let mut other = Vec::new();
    send(
        &mut ws,
        1,
        Request::Hello {
            client: "test".into(),
            version: ref_proto::PROTOCOL_VERSION,
            cwd: work.to_string_lossy().into(),
            token: Some("sekret".into()),
            notify: Vec::new(),
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        },
    )
    .await;
    let (ok, res, _) = response(&mut ws, 1, &mut other).await;
    assert!(ok);
    assert!(res["server_version"].is_string());

    send(
        &mut ws,
        2,
        Request::CreateSession {
            cwd: work.to_string_lossy().into(),
            agent: None,
            model: None,
            name: Some("ワーク".into()),
            goal: None,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, 2, &mut other).await;
    assert!(ok, "{err:?}");
    let sid = res["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(res["session"]["name"], "ワーク");
    assert_eq!(res["session"]["agent"], BUILD);

    // Duplicate name from a frontend -> error.
    send(
        &mut ws,
        3,
        Request::CreateSession {
            cwd: work.to_string_lossy().into(),
            agent: None,
            model: None,
            name: Some("ワーク".into()),
            goal: None,
        },
    )
    .await;
    let (ok, _, err) = response(&mut ws, 3, &mut other).await;
    assert!(!ok && err.unwrap().contains("already exists"));

    send(
        &mut ws,
        4,
        Request::Attach {
            session_id: sid.clone(),
            foreground: true,
            limit: None,
            goal: None,
        },
    )
    .await;
    let (ok, res, _) = response(&mut ws, 4, &mut other).await;
    assert!(ok);
    assert_eq!(res["snapshot"]["info"]["attached"], 1);

    send(&mut ws, 5, Request::ListSessions).await;
    let (ok, res, _) = response(&mut ws, 5, &mut other).await;
    assert!(ok);
    assert_eq!(res["sessions"].as_array().unwrap().len(), 1);

    send(
        &mut ws,
        6,
        Request::Prompt {
            session_id: sid.clone(),
            text: "ping".into(),
            images: vec![],
        },
    )
    .await;
    let (ok, _, _) = response(&mut ws, 6, &mut other).await;
    assert!(ok);
    // Wait for the assistant message to arrive as an event.
    let got = async {
        loop {
            let m = ws.next().await.unwrap().unwrap();
            let WsMsg::Text(t) = m else { continue };
            let f: ServerFrame = serde_json::from_str(&t).unwrap();
            if let ServerFrame::Event {
                event: ref_proto::SessionEvent::Message { message },
                ..
            } = f
                && message.role == ref_proto::Role::Assistant
                && message.time_end.is_some()
            {
                return message.raw_text();
            }
        }
    };
    let text = tokio::time::timeout(TIMEOUT, got).await.unwrap();
    assert_eq!(text, "pong");

    send(&mut ws, 7, Request::GetConfig { cwd: None }).await;
    let (ok, res, _) = response(&mut ws, 7, &mut other).await;
    assert!(ok);
    assert_eq!(res["config"]["models"][0]["id"], "m");

    send(
        &mut ws,
        8,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: None,
        },
    )
    .await;
    let (ok, res, _) = response(&mut ws, 8, &mut other).await;
    assert!(ok);
    assert_eq!(res["sessions"][0]["id"], sid.as_str());

    // Closing a foreground session from a frontend is allowed.
    send(
        &mut ws,
        9,
        Request::Close {
            session_id: sid.clone(),
        },
    )
    .await;
    let (ok, _, _) = response(&mut ws, 9, &mut other).await;
    assert!(ok);
    assert!(r.hub.sessions().is_empty());

    // Attach reloads from history.
    send(
        &mut ws,
        10,
        Request::Attach {
            session_id: sid.clone(),
            foreground: false,
            limit: None,
            goal: None,
        },
    )
    .await;
    let (ok, res, _) = response(&mut ws, 10, &mut other).await;
    assert!(ok);
    assert_eq!(res["snapshot"]["messages"].as_array().unwrap().len(), 2);
    assert_eq!(res["snapshot"]["info"]["attached"], 0);
}

#[tokio::test]
async fn ws_first_frame_must_be_hello_and_idle_zero_shuts_down() {
    let (r, url, work) = start("tok", 0).await;
    // Not hello first -> error + close.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("{url}?token=tok"))
        .await
        .unwrap();
    send(&mut ws, 1, Request::ListSessions).await;
    let mut other = Vec::new();
    let (ok, _, _) = response(&mut ws, 1, &mut other).await;
    assert!(!ok);
    drop(ws);
    // Idle timer is not armed before the first frontend completed Hello.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!r.hub.shutdown.is_cancelled());

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("{url}?token=tok"))
        .await
        .unwrap();
    send(
        &mut ws,
        1,
        Request::Hello {
            client: "t".into(),
            version: ref_proto::PROTOCOL_VERSION,
            cwd: work.to_string_lossy().into(),
            token: None,
            notify: Vec::new(),
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        },
    )
    .await;
    let (ok, _, _) = response(&mut ws, 1, &mut other).await;
    assert!(ok);
    ws.close(None).await.unwrap();
    drop(ws);
    let hub = r.hub.clone();
    wait_until("shutdown", Duration::from_secs(5), move || {
        hub.shutdown.is_cancelled()
    })
    .await;
}

async fn hello(ws: &mut Ws, cwd: &std::path::Path, notify: Vec<NotifyKind>) -> Value {
    let req = Request::Hello {
        client: "test".into(),
        version: ref_proto::PROTOCOL_VERSION,
        cwd: cwd.to_string_lossy().into(),
        token: None,
        notify,
        client_pid: None,
        relaunch_args: None,
        client_cwd: None,
    };
    send(ws, 1, req).await;
    let (ok, result, err) = response(ws, 1, &mut Vec::new()).await;
    assert!(ok, "{err:?}");
    result
}

#[tokio::test]
async fn hello_reports_protocol_and_notifications_follow_focus() {
    let (_r, url, work) = start("", -1).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let result = hello(&mut ws, &work, vec![NotifyKind::TurnDone]).await;
    assert_eq!(result["protocol"], ref_proto::PROTOCOL_VERSION);

    let mut other = Vec::new();
    let create = Request::CreateSession {
        cwd: work.to_string_lossy().into(),
        agent: None,
        model: None,
        name: None,
        goal: None,
    };
    send(&mut ws, 2, create).await;
    let (_, res, _) = response(&mut ws, 2, &mut other).await;
    let sid = res["session"]["id"].as_str().unwrap().to_string();

    // In front and showing the session: no notification.
    let focus = Request::SetFocus {
        focused: true,
        sessions: vec![sid.clone()],
    };
    send(&mut ws, 3, focus).await;
    assert!(response(&mut ws, 3, &mut other).await.0);
    let prompt = || Request::Prompt {
        session_id: sid.clone(),
        text: "hi".into(),
        images: vec![],
    };
    send(&mut ws, 4, prompt()).await;
    assert!(response(&mut ws, 4, &mut other).await.0);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let notified = |frames: &[ServerFrame]| {
        frames
            .iter()
            .any(|f| matches!(f, ServerFrame::Notify { .. }))
    };
    send(&mut ws, 5, Request::Ping).await;
    response(&mut ws, 5, &mut other).await;
    assert!(!notified(&other), "{other:?}");

    // Window in the background: the next turn is announced.
    let blur = Request::SetFocus {
        focused: false,
        sessions: vec![sid.clone()],
    };
    send(&mut ws, 6, blur).await;
    assert!(response(&mut ws, 6, &mut other).await.0);
    send(&mut ws, 7, prompt()).await;
    assert!(response(&mut ws, 7, &mut other).await.0);
    let fut = async {
        while let Some(m) = ws.next().await {
            let Ok(WsMsg::Text(t)) = m else { continue };
            if let ServerFrame::Notify {
                session_id,
                notify_kind,
                detail,
                ..
            } = serde_json::from_str(&t).unwrap()
            {
                return (session_id, notify_kind, detail);
            }
        }
        panic!("socket closed")
    };
    let (session_id, kind, detail) = tokio::time::timeout(TIMEOUT, fut)
        .await
        .expect("notification timeout");
    assert_eq!(
        (session_id, kind, detail),
        (sid, NotifyKind::TurnDone, None)
    );
}

#[tokio::test]
async fn list_dirs_answers_with_sorted_sub_directories() {
    let (_r, url, work) = start("", -1).await;
    for d in ["beta", "Alpha", "gamma/inner", ".hidden"] {
        std::fs::create_dir_all(work.join(d)).unwrap();
    }
    std::fs::write(work.join("file.txt"), "x").unwrap();
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    hello(&mut ws, &work, vec![]).await;
    let mut other = Vec::new();
    let canonical = dunce::canonicalize(&work).unwrap();

    // Relative to the connection's cwd.
    send(
        &mut ws,
        2,
        Request::ListDirs {
            path: ".".into(),
            cwd: None,
            include_files: false,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, 2, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(res["path"], canonical.to_string_lossy().as_ref());
    assert_eq!(
        res["dirs"],
        serde_json::json!([".hidden", "Alpha", "beta", "gamma"])
    );

    // Absolute and normalized.
    let messy = format!("{}/gamma/../gamma/inner", work.display());
    send(
        &mut ws,
        3,
        Request::ListDirs {
            path: messy,
            cwd: None,
            include_files: false,
        },
    )
    .await;
    let (ok, res, _) = response(&mut ws, 3, &mut other).await;
    assert!(ok);
    assert_eq!(
        res["path"],
        canonical
            .join("gamma")
            .join("inner")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(res["dirs"], serde_json::json!([]));

    // Without a configured home directory `~` is just a missing name.
    send(
        &mut ws,
        4,
        Request::ListDirs {
            path: "~".into(),
            cwd: None,
            include_files: false,
        },
    )
    .await;
    let (ok, _, err, code) = response_coded(&mut ws, 4, &mut other).await;
    assert!(!ok && err.is_some());
    assert_eq!(code.as_deref(), Some(ref_proto::ERR_DIR_NOT_FOUND));

    // Errors: missing path or non-directory gets ERR_DIR_NOT_FOUND; empty path and other I/O errors have no code.
    for (id, path, expected_code) in [
        (5, "nowhere", Some(ref_proto::ERR_DIR_NOT_FOUND)),
        (6, "file.txt", Some(ref_proto::ERR_DIR_NOT_FOUND)),
        (7, "  ", None),
    ] {
        send(
            &mut ws,
            id,
            Request::ListDirs {
                path: path.into(),
                cwd: None,
                include_files: false,
            },
        )
        .await;
        let (ok, _, err, code) = response_coded(&mut ws, id, &mut other).await;
        assert!(!ok && err.is_some(), "{path}");
        assert_eq!(code.as_deref(), expected_code, "{path}");
    }

    // Other canonicalize I/O failure (e.g. ENOTDIR on file.txt/sub): uncoded and does not claim "does not exist".
    #[cfg(unix)]
    {
        send(
            &mut ws,
            8,
            Request::ListDirs {
                path: "file.txt/sub".into(),
                cwd: None,
                include_files: false,
            },
        )
        .await;
        let (ok, _, err, code) = response_coded(&mut ws, 8, &mut other).await;
        assert!(!ok);
        assert_eq!(code, None);
        let err = err.unwrap();
        assert!(!err.starts_with("Directory does not exist:"), "{err}");
    }
}

#[tokio::test]
async fn list_dirs_expands_the_configured_home() {
    let m = mock(Arc::new(|_, _| Reply::Text("pong".into()))).await;
    let dir = temp_dir("ws-home");
    let home = dir.join("home");
    std::fs::create_dir_all(home.join("docs")).unwrap();
    let cfg = config(&m.url);
    let mut opts = hub_options(cfg, &dir);
    opts.home = Some(home.clone());
    let hub = ref_server::Hub::new(opts);
    let conn = hub.add_conn();
    conn.lock().cwd = dir.to_string_lossy().into();
    for path in ["~", "~/"] {
        let req = Request::ListDirs {
            path: path.into(),
            cwd: None,
            include_files: false,
        };
        let res = ref_server::api::handle(&hub, &conn, req).await.unwrap();
        let canonical = dunce::canonicalize(&home).unwrap();
        assert_eq!(res["path"], canonical.to_string_lossy().as_ref(), "{path}");
        assert_eq!(res["dirs"], serde_json::json!(["docs"]));
    }
}

#[tokio::test]
async fn frames_before_hello_are_refused() {
    let (_r, url, _work) = start("", -1).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let focus = Request::SetFocus {
        focused: true,
        sessions: vec![],
    };
    send(&mut ws, 1, focus).await;
    let (ok, _, err) = response(&mut ws, 1, &mut Vec::new()).await;
    assert!(!ok);
    assert!(err.unwrap().contains("hello"));
    // The server hangs up afterwards.
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(m) = ws.next().await {
            if m.is_err() {
                return;
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "the connection is closed");
}

#[cfg(unix)]
#[tokio::test]
async fn list_dirs_skips_names_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let m = mock(Arc::new(|_, _| Reply::Text("pong".into()))).await;
    let dir = temp_dir("ws-utf8");
    std::fs::create_dir_all(dir.join("good")).unwrap();
    let bad = dir.join(std::ffi::OsStr::from_bytes(b"bad\xff"));
    if let Err(e) = std::fs::create_dir_all(&bad) {
        // APFS refuses names that are not valid UTF-8: nothing to test there.
        assert_eq!(e.raw_os_error(), Some(libc::EILSEQ), "{e}");
        eprintln!("skipped: this filesystem refuses non-UTF-8 names");
        return;
    }
    let cfg = config(&m.url);
    let hub = ref_server::Hub::new(hub_options(cfg, &dir));
    let conn = hub.add_conn();
    conn.lock().cwd = dir.to_string_lossy().into();
    let req = Request::ListDirs {
        path: ".".into(),
        cwd: None,
        include_files: false,
    };
    let res = ref_server::api::handle(&hub, &conn, req).await.unwrap();
    let names: Vec<&str> = res["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d.as_str())
        .filter(|d| *d == "good" || d.contains("bad") || d.contains('\u{fffd}'))
        .collect();
    assert_eq!(names, ["good"]);
}

#[tokio::test]
async fn hello_version_mismatch_is_refused_and_does_not_mark_frontend_joined() {
    let (r, url, work) = start("sekret", 0).await;
    let server_ver = ref_proto::APP_VERSION;
    let proto = ref_proto::PROTOCOL_VERSION;

    // Older and newer clients are refused with ERR_PROTOCOL_MISMATCH and the socket closes.
    for (bad_ver, client, expect_substr) in [
        (
            proto - 1,
            "ref-gui",
            "Update the client to the same version as ref-server.",
        ),
        (
            proto + 1,
            "ref",
            "Restart the backend with the same version as the client",
        ),
    ] {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("{url}?token=sekret"))
            .await
            .unwrap();
        send(
            &mut ws,
            1,
            Request::Hello {
                client: client.into(),
                version: bad_ver,
                cwd: work.to_string_lossy().into(),
                token: None,
                notify: Vec::new(),
                client_pid: None,
                relaunch_args: None,
                client_cwd: None,
            },
        )
        .await;
        let (ok, _, err, code) = response_coded(&mut ws, 1, &mut Vec::new()).await;
        assert!(!ok);
        assert_eq!(code.as_deref(), Some(ref_proto::ERR_PROTOCOL_MISMATCH));
        let err = err.unwrap();
        assert!(err.contains(server_ver), "{err}");
        assert!(err.contains(&format!("protocol {proto}")), "{err}");
        assert!(err.contains(&format!("protocol {bad_ver}")), "{err}");
        assert!(err.contains(&format!("({client})")), "{err}");
        assert!(err.contains(expect_substr), "{err}");
        let closed = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(m) = ws.next().await {
                if m.is_err() || matches!(m, Ok(WsMsg::Close(_))) {
                    return;
                }
            }
        })
        .await;
        assert!(closed.is_ok(), "server closes the refused connection");
    }

    // Refused clients did not call frontend_joined, so idle_timeout = 0 did not shut down.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!r.hub.shutdown.is_cancelled());

    // Bad token still fails before the version check (even with a wrong version).
    let (mut ws, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
    send(
        &mut ws,
        1,
        Request::Hello {
            client: "ref-gui".into(),
            version: proto - 1,
            cwd: work.to_string_lossy().into(),
            token: Some("wrong".into()),
            notify: Vec::new(),
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        },
    )
    .await;
    let (ok, _, err, code) = response_coded(&mut ws, 1, &mut Vec::new()).await;
    assert!(!ok);
    assert_eq!(code, None);
    assert!(err.unwrap().contains("token"));

    // Control client (`ref-server-cli`) is exempt from the version check.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("{url}?token=sekret"))
        .await
        .unwrap();
    send(
        &mut ws,
        1,
        Request::Hello {
            client: "ref-server-cli".into(),
            version: proto - 1,
            cwd: work.to_string_lossy().into(),
            token: None,
            notify: Vec::new(),
            client_pid: None,
            relaunch_args: None,
            client_cwd: None,
        },
    )
    .await;
    let (ok, _, err, code) = response_coded(&mut ws, 1, &mut Vec::new()).await;
    assert!(ok, "{err:?} {code:?}");
}

#[tokio::test]
async fn list_history_filters_by_creator_and_query() {
    let (r, url, work) = start("", -1).await;
    let cwd_str = work.to_string_lossy().into_owned();

    // Closed parent session ("boss") + closed child ("closed-sub").
    let boss = ref_server::ops::create_session(
        &r.hub,
        ref_server::ops::CreateOpts {
            cwd: cwd_str.clone(),
            agent: None,
            model: None,
            name: Some("boss".into()),
            unique_suffix: false,
            parent: None,
            must_report: false,
            goal: None,
        },
    )
    .await
    .unwrap();
    {
        let mut st = boss.lock();
        st.info.title = "Boss Orchestrator".into();
        st.info.updated_at = 100;
        st.messages.push(ref_server::session::user_message(
            ref_proto::MessageSource::Human,
            "start".into(),
            vec![],
        ));
    }
    let boss_id = boss.id.clone();

    let closed_child = ref_server::ops::create_session(
        &r.hub,
        ref_server::ops::CreateOpts {
            cwd: cwd_str.clone(),
            agent: None,
            model: None,
            name: Some("closed-sub".into()),
            unique_suffix: false,
            parent: Some(boss_id.clone()),
            must_report: false,
            goal: None,
        },
    )
    .await
    .unwrap();
    {
        let mut st = closed_child.lock();
        st.info.title = "Parse config".into();
        st.info.updated_at = 200;
        st.messages.push(ref_server::session::user_message(
            ref_proto::MessageSource::Human,
            "parse".into(),
            vec![],
        ));
    }

    // Live child (0 messages, never persisted) + live user-created session.
    let live_child = ref_server::ops::create_session(
        &r.hub,
        ref_server::ops::CreateOpts {
            cwd: cwd_str.clone(),
            agent: None,
            model: None,
            name: Some("live-sub".into()),
            unique_suffix: false,
            parent: Some(boss_id.clone()),
            must_report: false,
            goal: None,
        },
    )
    .await
    .unwrap();
    live_child.lock().info.updated_at = 300;

    let user_live = ref_server::ops::create_session(
        &r.hub,
        ref_server::ops::CreateOpts {
            cwd: cwd_str,
            agent: None,
            model: None,
            name: Some("solo".into()),
            unique_suffix: false,
            parent: None,
            must_report: false,
            goal: None,
        },
    )
    .await
    .unwrap();
    {
        let mut st = user_live.lock();
        st.info.title = "Standalone Task".into();
        st.info.updated_at = 400;
        st.messages.push(ref_server::session::user_message(
            ref_proto::MessageSource::Human,
            "hi".into(),
            vec![],
        ));
    }
    let user_live_id = user_live.id.clone();

    // Persist and close `boss` and `closed_child` so parent lookup must hit SQLite.
    ref_server::ops::close_session(&r.hub, &closed_child).await;
    ref_server::ops::close_session(&r.hub, &boss).await;
    r.hub.store.flush().unwrap();
    for (sid, expected_updated) in [(&closed_child.id, 200i64), (&boss_id, 100i64)] {
        let mut p = r.hub.store.load(sid).unwrap();
        assert!(p.info.closed_at.is_some());
        assert_eq!(p.info.updated_at, expected_updated);
        p.info.closed_at = Some(expected_updated);
        r.hub.store.save(p);
    }
    r.hub.store.flush().unwrap();

    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    hello(&mut ws, &work, vec![]).await;
    let mut other = Vec::new();

    let list_ids = |res: &Value| -> Vec<String> {
        res["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect()
    };

    // creator = "user": user_live and closed boss.
    send(
        &mut ws,
        2,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: Some("user".into()),
            query: None,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, 2, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(list_ids(&res), vec![user_live_id.clone(), boss_id.clone()]);

    // creator = "boss" (closed parent name): finds both closed_child and unpersisted live_child.
    send(
        &mut ws,
        3,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: Some("BOSS".into()),
            query: None,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, 3, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(
        list_ids(&res),
        vec![live_child.id.clone(), closed_child.id.clone()]
    );

    // query matching parent title includes closed boss + both children.
    send(
        &mut ws,
        4,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: Some("orchestrator".into()),
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, 4, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(
        list_ids(&res),
        vec![
            live_child.id.clone(),
            closed_child.id.clone(),
            boss_id.clone()
        ]
    );

    // Rename live session in memory without flushing; live overlay reflects the new name.
    send(
        &mut ws,
        5,
        Request::Rename {
            session_id: user_live_id.clone(),
            name: "renamed-alpha".into(),
        },
    )
    .await;
    let (ok, _, err) = response(&mut ws, 5, &mut other).await;
    assert!(ok, "{err:?}");

    send(
        &mut ws,
        6,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: Some("solo".into()),
        },
    )
    .await;
    let (ok, res, _) = response(&mut ws, 6, &mut other).await;
    assert!(ok);
    assert!(list_ids(&res).is_empty(), "{res}");

    send(
        &mut ws,
        7,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: Some("renamed-alpha".into()),
        },
    )
    .await;
    let (ok, res, _) = response(&mut ws, 7, &mut other).await;
    assert!(ok);
    assert_eq!(list_ids(&res), vec![user_live_id]);
}

#[tokio::test]
async fn set_pinned_live_and_history_persists_and_sorts() {
    let (_r, url, work) = start("", -1).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    hello(&mut ws, &work, vec![]).await;
    let mut other = Vec::new();

    let mut next_id = 2u64;
    let mut req_id = || {
        let id = next_id;
        next_id += 1;
        id
    };

    async fn create_named(ws: &mut Ws, cwd: &std::path::Path, id: u64, name: &str) {
        send(
            ws,
            id,
            Request::CreateSession {
                cwd: cwd.to_string_lossy().into_owned(),
                agent: None,
                model: None,
                name: Some(name.to_string()),
                goal: None,
            },
        )
        .await;
    }

    let id1 = req_id();
    create_named(&mut ws, &work, id1, "older").await;
    let (ok, res, err) = response(&mut ws, id1, &mut other).await;
    assert!(ok, "{err:?}");
    let old_id = res["session"]["id"].as_str().unwrap().to_string();

    let id2 = req_id();
    send(
        &mut ws,
        id2,
        Request::Prompt {
            session_id: old_id.clone(),
            text: "hello old".into(),
            images: vec![],
        },
    )
    .await;
    assert!(response(&mut ws, id2, &mut other).await.0);

    tokio::time::sleep(Duration::from_millis(20)).await;

    let id3 = req_id();
    create_named(&mut ws, &work, id3, "newer").await;
    let (ok, res, err) = response(&mut ws, id3, &mut other).await;
    assert!(ok, "{err:?}");
    let new_id = res["session"]["id"].as_str().unwrap().to_string();

    let id4 = req_id();
    send(
        &mut ws,
        id4,
        Request::Prompt {
            session_id: new_id.clone(),
            text: "hello new".into(),
            images: vec![],
        },
    )
    .await;
    assert!(response(&mut ws, id4, &mut other).await.0);

    // Wait for both prompts to finish before closing later.
    wait_until("turns finished", TIMEOUT, || {
        _r.hub
            .sessions()
            .iter()
            .all(|s| s.info().status == ref_proto::SessionStatus::Idle)
    })
    .await;

    // 1. Pinning a live session updates SessionInfo.pinned_at and broadcasts ServerFrame::Sessions.
    other.clear();
    let id5 = req_id();
    send(
        &mut ws,
        id5,
        Request::SetPinned {
            session_id: old_id.clone(),
            pinned: true,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, id5, &mut other).await;
    assert!(ok, "{err:?}");
    let pinned_at = res["session"]["pinned_at"]
        .as_i64()
        .expect("live pinned_at");
    assert_eq!(res["session"]["id"], old_id);

    let saw_sessions_pinned = async {
        if other.iter().any(|f| {
            matches!(f, ServerFrame::Sessions { sessions } if sessions.iter().any(|s| s.id == old_id && s.pinned_at == Some(pinned_at)))
        }) {
            return;
        }
        while let Some(m) = ws.next().await {
            let Ok(WsMsg::Text(t)) = m else { continue };
            let f: ServerFrame = serde_json::from_str(&t).unwrap();
            if let ServerFrame::Sessions { sessions } = f
                && sessions
                    .iter()
                    .any(|s| s.id == old_id && s.pinned_at == Some(pinned_at))
            {
                return;
            }
        }
        panic!("socket closed before Sessions broadcast");
    };
    tokio::time::timeout(TIMEOUT, saw_sessions_pinned)
        .await
        .expect("Sessions broadcast timeout");

    // Closing persists pinned_at into history and re-attaching restores it.
    let id6 = req_id();
    send(
        &mut ws,
        id6,
        Request::Close {
            session_id: old_id.clone(),
        },
    )
    .await;
    assert!(response(&mut ws, id6, &mut other).await.0);

    let id7 = req_id();
    send(
        &mut ws,
        id7,
        Request::Attach {
            session_id: old_id.clone(),
            foreground: false,
            limit: None,
            goal: None,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, id7, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(res["snapshot"]["info"]["pinned_at"], pinned_at);

    // Unpin and close both sessions so both live only in history.
    let id8 = req_id();
    send(
        &mut ws,
        id8,
        Request::SetPinned {
            session_id: old_id.clone(),
            pinned: false,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, id8, &mut other).await;
    assert!(ok, "{err:?}");
    assert!(res["session"]["pinned_at"].is_null());

    for (idx, sid) in [&old_id, &new_id].into_iter().enumerate() {
        if idx > 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let id = req_id();
        send(
            &mut ws,
            id,
            Request::Close {
                session_id: sid.clone(),
            },
        )
        .await;
        assert!(response(&mut ws, id, &mut other).await.0);
    }
    assert!(_r.hub.sessions().is_empty());

    let list_ids = |res: &Value| -> Vec<String> {
        res["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect()
    };

    let id9 = req_id();
    send(
        &mut ws,
        id9,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: None,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, id9, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(list_ids(&res), vec![new_id.clone(), old_id.clone()]);

    // 2. Pinning a closed history session broadcasts HistoryChanged and sorts it first.
    other.clear();
    let id10 = req_id();
    send(
        &mut ws,
        id10,
        Request::SetPinned {
            session_id: old_id.clone(),
            pinned: true,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, id10, &mut other).await;
    assert!(ok, "{err:?}");
    assert!(res["session"]["pinned_at"].as_i64().is_some());
    let frames = &other;
    let has_pinned = frames.iter().any(|f| {
        matches!(
            f,
            ServerFrame::HistoryChanged {
                change: Some(ref_proto::HistoryChange::Pinned { session }),
                total: Some(2),
            } if session.id == old_id && session.pinned_at.is_some()
        )
    });
    assert!(has_pinned, "expected HistoryChanged broadcast: {frames:?}");

    let id11 = req_id();
    send(
        &mut ws,
        id11,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: None,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, id11, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(list_ids(&res), vec![old_id.clone(), new_id.clone()]);

    // Unpinning a closed history session broadcasts HistoryChanged and restores normal order.
    other.clear();
    let id12 = req_id();
    send(
        &mut ws,
        id12,
        Request::SetPinned {
            session_id: old_id.clone(),
            pinned: false,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, id12, &mut other).await;
    assert!(ok, "{err:?}");
    assert!(res["session"]["pinned_at"].is_null());
    let frames = &other;
    let has_unpinned = frames.iter().any(|f| {
        matches!(
            f,
            ServerFrame::HistoryChanged {
                change: Some(ref_proto::HistoryChange::Pinned { session }),
                total: Some(2),
            } if session.id == old_id && session.pinned_at.is_none()
        )
    });
    assert!(
        has_unpinned,
        "expected HistoryChanged broadcast on unpin: {frames:?}"
    );

    let id13 = req_id();
    send(
        &mut ws,
        id13,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: None,
        },
    )
    .await;
    let (ok, res, err) = response(&mut ws, id13, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(list_ids(&res), vec![new_id, old_id]);

    // Missing session fails cleanly.
    let id14 = req_id();
    send(
        &mut ws,
        id14,
        Request::SetPinned {
            session_id: "ses_nonexistent".into(),
            pinned: true,
        },
    )
    .await;
    let (ok, _, err) = response(&mut ws, id14, &mut other).await;
    assert!(!ok);
    assert!(err.unwrap().contains("not found"));
}

#[tokio::test]
async fn list_history_pagination_and_exclude_live() {
    let (r, url, work) = start("", -1).await;
    let cwd_a = work.join("proj_a");
    let cwd_b = work.join("proj_b");
    std::fs::create_dir_all(&cwd_a).unwrap();
    std::fs::create_dir_all(&cwd_b).unwrap();
    let cwd_a_str = cwd_a.to_string_lossy().into_owned();
    let cwd_b_str = cwd_b.to_string_lossy().into_owned();

    let make_session = |cwd: &str,
                        name: &str,
                        updated_at: i64,
                        pinned_at: Option<i64>,
                        parent: Option<String>,
                        title: &str| {
        let hub = r.hub.clone();
        let cwd = cwd.to_string();
        let name = name.to_string();
        let title = title.to_string();
        async move {
            let s = ref_server::ops::create_session(
                &hub,
                ref_server::ops::CreateOpts {
                    cwd,
                    agent: None,
                    model: None,
                    name: Some(name),
                    unique_suffix: false,
                    parent,
                    must_report: false,
                    goal: None,
                },
            )
            .await
            .unwrap();
            {
                let mut st = s.lock();
                st.info.title = title;
                st.info.updated_at = updated_at;
                st.info.pinned_at = pinned_at;
                st.messages.push(ref_server::session::user_message(
                    ref_proto::MessageSource::Human,
                    "msg".into(),
                    vec![],
                ));
            }
            s
        }
    };

    // Mix of pinned + unpinned, live + closed, plus a creator/query subset.
    let s_live_pin =
        make_session(&cwd_a_str, "live-pin", 100, Some(900), None, "needle alpha").await;
    let s_live_top = make_session(&cwd_b_str, "live-top", 500, None, None, "other").await;
    let s_live_mid = make_session(
        &cwd_a_str,
        "live-mid",
        300,
        None,
        Some(s_live_pin.id.clone()),
        "needle beta",
    )
    .await;

    let s_db_pin = make_session(&cwd_a_str, "db-pin", 50, Some(700), None, "needle gamma").await;
    let s_db_high = make_session(
        &cwd_a_str,
        "db-high",
        400,
        None,
        Some(s_live_pin.id.clone()),
        "needle delta",
    )
    .await;
    let s_db_low = make_session(&cwd_b_str, "db-low", 200, None, None, "other").await;
    let s_db_oldest =
        make_session(&cwd_a_str, "db-oldest", 100, None, None, "needle epsilon").await;

    for s in [&s_db_pin, &s_db_high, &s_db_low, &s_db_oldest] {
        ref_server::ops::close_session(&r.hub, s).await;
    }
    r.hub.store.flush().unwrap();
    for s in [&s_db_pin, &s_db_high, &s_db_low, &s_db_oldest] {
        let mut p = r.hub.store.load(&s.id).unwrap();
        assert!(p.info.closed_at.is_some());
        p.info.closed_at = Some(p.info.updated_at);
        r.hub.store.save(p);
    }
    r.hub.store.flush().unwrap();

    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    hello(&mut ws, &work, vec![]).await;
    let mut other = Vec::new();
    let mut next_id = 2u64;
    let mut req_id = || {
        let id = next_id;
        next_id += 1;
        id
    };
    let list_ids = |res: &Value| -> Vec<String> {
        res["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect()
    };

    // 1. Full list establishes ground truth order (7 total: 3 live + 4 db).
    let id_all = req_id();
    send(
        &mut ws,
        id_all,
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: None,
        },
    )
    .await;
    let (ok, res_all, err) = response(&mut ws, id_all, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(res_all["total"].as_u64(), Some(7));
    let expected_all = vec![
        s_live_pin.id.clone(),
        s_db_pin.id.clone(),
        s_live_top.id.clone(),
        s_db_high.id.clone(),
        s_live_mid.id.clone(),
        s_db_low.id.clone(),
        s_db_oldest.id.clone(),
    ];
    assert_eq!(list_ids(&res_all), expected_all);

    // 2. Paginate across all 7 sessions with page size 2; concatenation matches ground truth.
    let mut paged = Vec::new();
    for off in [0usize, 2, 4, 6] {
        let id = req_id();
        send(
            &mut ws,
            id,
            Request::ListHistory {
                cwd: None,
                limit: Some(2),
                offset: Some(off),
                exclude_live: None,
                creator: None,
                query: None,
            },
        )
        .await;
        let (ok, res, err) = response(&mut ws, id, &mut other).await;
        assert!(ok, "{err:?}");
        assert_eq!(res["total"].as_u64(), Some(7));
        paged.extend(list_ids(&res));
    }
    assert_eq!(paged, expected_all);

    // 3. offset >= total and limit == 0 both return [] with accurate total.
    for (lim, off) in [(Some(2), Some(7)), (Some(2), Some(50)), (Some(0), Some(0))] {
        let id = req_id();
        send(
            &mut ws,
            id,
            Request::ListHistory {
                cwd: None,
                limit: lim,
                offset: off,
                exclude_live: None,
                creator: None,
                query: None,
            },
        )
        .await;
        let (ok, res, err) = response(&mut ws, id, &mut other).await;
        assert!(ok, "{err:?}");
        assert_eq!(res["total"].as_u64(), Some(7));
        assert!(list_ids(&res).is_empty(), "{res}");
    }

    // 4. Filtered pagination (cwd + creator + query).
    let id_fc = req_id();
    send(
        &mut ws,
        id_fc,
        Request::ListHistory {
            cwd: Some(cwd_a_str.clone()),
            limit: Some(1),
            offset: Some(1),
            exclude_live: None,
            creator: Some("live-pin".into()),
            query: Some("needle".into()),
        },
    )
    .await;
    let (ok, res_fc, err) = response(&mut ws, id_fc, &mut other).await;
    assert!(ok, "{err:?}");
    assert_eq!(res_fc["total"].as_u64(), Some(2));
    assert_eq!(list_ids(&res_fc), vec![s_live_mid.id.clone()]);

    // 5. exclude_live: Some(true) excludes live sessions from both rows and total.
    let expected_db = vec![
        s_db_pin.id.clone(),
        s_db_high.id.clone(),
        s_db_low.id.clone(),
        s_db_oldest.id.clone(),
    ];
    let mut db_paged = Vec::new();
    for off in [0usize, 2, 4] {
        let id = req_id();
        send(
            &mut ws,
            id,
            Request::ListHistory {
                cwd: None,
                limit: Some(2),
                offset: Some(off),
                exclude_live: Some(true),
                creator: None,
                query: None,
            },
        )
        .await;
        let (ok, res, err) = response(&mut ws, id, &mut other).await;
        assert!(ok, "{err:?}");
        assert_eq!(res["total"].as_u64(), Some(4));
        db_paged.extend(list_ids(&res));
    }
    assert_eq!(db_paged, expected_db);
}
