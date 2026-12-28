//! End-to-end tests for profiles.json external paths, remote config subscriptions,
//! conditional caching (ETag / Last-Modified / SHA-256), ReloadConfig refresh,
//! revision-checked structural edits and silent background auto-update.

mod common;

use common::*;
use ref_config::Config;
use ref_proto::{
    ConfigFilesInfo, ConfigResetPreview, ConfigSubscriptionInput, EditStatus, Request, ResetTarget,
    ServerFrame,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
struct RecordedReq {
    path: String,
    headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct MockResp {
    status: u16,
    reason: &'static str,
    headers: Vec<(String, String)>,
    body: String,
}

impl MockResp {
    fn ok_json(body: String, etag: Option<&str>, last_modified: Option<&str>) -> Self {
        let mut headers = vec![("Content-Type".into(), "application/json".into())];
        if let Some(tag) = etag {
            headers.push(("ETag".into(), tag.into()));
        }
        if let Some(lm) = last_modified {
            headers.push(("Last-Modified".into(), lm.into()));
        }
        Self {
            status: 200,
            reason: "OK",
            headers,
            body,
        }
    }

    fn not_modified() -> Self {
        Self {
            status: 304,
            reason: "Not Modified",
            headers: Vec::new(),
            body: String::new(),
        }
    }

    fn error(status: u16, reason: &'static str, body: &str) -> Self {
        Self {
            status,
            reason,
            headers: vec![("Content-Type".into(), "text/plain".into())],
            body: body.into(),
        }
    }
}

async fn read_http_req(sock: &mut tokio::net::TcpStream) -> Option<RecordedReq> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head.split("\r\n");
    let req_line = lines.next()?;
    let path = req_line.split_whitespace().nth(1)?.to_string();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Some(RecordedReq { path, headers })
}

struct MockHttpServer {
    base: String,
    recorded: Arc<Mutex<Vec<RecordedReq>>>,
    hits: Arc<AtomicUsize>,
    handle: tokio::task::JoinHandle<()>,
}

async fn start_http_server(
    handler: Arc<dyn Fn(&RecordedReq) -> MockResp + Send + Sync>,
) -> MockHttpServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let hits = Arc::new(AtomicUsize::new(0));
    let recorded_c = recorded.clone();
    let hits_c = hits.clone();

    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let Some(req) = read_http_req(&mut sock).await else {
                continue;
            };
            hits_c.fetch_add(1, Ordering::SeqCst);
            recorded_c.lock().unwrap().push(req.clone());
            let resp = handler(&req);
            respond(&mut sock, resp).await;
        }
    });

    MockHttpServer {
        base: format!("http://{addr}"),
        recorded,
        hits,
        handle,
    }
}

async fn respond(sock: &mut tokio::net::TcpStream, resp: MockResp) {
    let mut raw = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.reason,
        resp.body.len()
    );
    for (k, v) in resp.headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    raw.push_str("\r\n");
    raw.push_str(&resp.body);
    let _ = sock.write_all(raw.as_bytes()).await;
}

fn sub_input(
    name: Option<&str>,
    url: String,
    auto_update: bool,
    interval: u32,
) -> ConfigSubscriptionInput {
    ConfigSubscriptionInput {
        name: name.map(str::to_string),
        url,
        auto_update,
        interval_minutes: interval,
        update_on_startup: None,
    }
}

fn make_hub_with_cfg_dir(dir: &std::path::Path, cfg_dir: &std::path::Path) -> Arc<ref_server::Hub> {
    let cfg_dir_loader = cfg_dir.to_path_buf();
    let mut opts = hub_options(Config::default(), dir);
    opts.home = None;
    opts.config_dir = Some(cfg_dir.to_path_buf());
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    opts.server_cwd = Some(work.clone());
    opts.config_loader = Arc::new(move |cwd| {
        ref_config::load_in(
            None,
            std::slice::from_ref(&cfg_dir_loader),
            Some(&work),
            cwd,
            &|_| None,
        )
    });
    ref_server::Hub::new(opts)
}

#[tokio::test]
async fn subscription_lifecycle_preserves_edits_until_unlink() {
    let mode = Arc::new(Mutex::new("v1"));
    let mode_c = mode.clone();
    let v1_body =
        "{\n  \"$name\": \"Remote V1\",\n  \"model\": \"p/m1\",\n  \"proxy\": \"direct\"\n}\n"
            .to_string();
    let v2_body =
        "{\n  \"$name\": \"Remote V2\",\n  \"model\": \"p/m2\",\n  \"proxy\": \"direct\"\n}\n"
            .to_string();
    let v1_c = v1_body.clone();
    let v2_c = v2_body.clone();

    let srv = start_http_server(Arc::new(move |_req| {
        let cur = *mode_c.lock().unwrap();
        match cur {
            "v1" => MockResp::ok_json(
                v1_c.clone(),
                Some("\"etag-v1\""),
                Some("Wed, 01 Jan 2025 00:00:00 GMT"),
            ),
            "304" => MockResp::not_modified(),
            "v2" => MockResp::ok_json(v2_c.clone(), Some("\"etag-v2\""), None),
            "bad_json" => MockResp::ok_json("{ broken".into(), None, None),
            "array" => MockResp::ok_json("[1,2,3]".into(), None, None),
            "500" => MockResp::error(500, "Internal Server Error", "boom"),
            _ => MockResp::error(404, "Not Found", "missing"),
        }
    }))
    .await;
    let (base, recorded, hits, server) = (srv.base, srv.recorded, srv.hits, srv.handle);
    let dir = temp_dir("sub-lifecycle");
    let cfg_dir = dir.join("config");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let hub = make_hub_with_cfg_dir(&dir, &cfg_dir);
    let conn = hello_conn(&hub);
    conn.lock().cwd = work.to_string_lossy().into_owned();

    // Validation errors for URL scheme and interval < 5.
    assert!(ref_server::subscriptions::validate_subscription_url("file:///etc/passwd").is_err());
    assert!(
        ref_server::subscriptions::validate_subscription_url("ftp://example.com/a.json").is_err()
    );
    assert!(ref_server::subscriptions::validate_subscription_url("").is_err());
    let bad_interval = ref_server::api::handle(
        &hub,
        &conn,
        Request::CreateConfigFile {
            label: None,
            clone_current: false,
            content: None,
            cwd: None,
            file: Some("profiles/team.json".into()),
            subscription: Some(sub_input(
                Some("Team"),
                format!("{base}/team.json?token=super-secret"),
                true,
                4,
            )),
        },
    )
    .await
    .unwrap_err();
    assert!(
        bad_interval.message.contains("at least 5"),
        "{bad_interval}"
    );

    // 1. Create subscription in subdirectory using http:// and verify User-Agent header.
    let sub_url = format!("{base}/team.json?token=super-secret");
    let created: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::CreateConfigFile {
                label: None,
                clone_current: false,
                content: None,
                cwd: None,
                file: Some("profiles/team.json".into()),
                subscription: Some(sub_input(Some("Team Sub"), sub_url.clone(), false, 30)),
            },
        )
        .await,
    )
    .unwrap();
    assert_eq!(created.selected_file, "profiles/team.json");
    assert_eq!(created.raw_text, v1_body);
    let entry = created
        .files
        .iter()
        .find(|f| f.file == "profiles/team.json")
        .expect("subscribed entry listed");
    assert_eq!(entry.label.as_deref(), Some("Team Sub"));
    assert!(!entry.is_external);
    let first_updated = entry
        .subscription
        .as_ref()
        .unwrap()
        .last_updated_at
        .unwrap();
    assert!(
        entry
            .subscription
            .as_ref()
            .unwrap()
            .last_checked_at
            .is_some()
    );
    assert_eq!(
        recorded.lock().unwrap()[0].path,
        "/team.json?token=super-secret"
    );
    assert_eq!(
        recorded.lock().unwrap()[0]
            .headers
            .get("user-agent")
            .map(String::as_str),
        Some(format!("ref/{}", ref_proto::APP_VERSION).as_str())
    );
    assert!(cfg_dir.join("subscriptions-state.json").exists());

    // 2. 304 Not Modified sends conditional headers and preserves last_updated_at.
    *mode.lock().unwrap() = "304";
    let refreshed_304: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::RefreshConfigSubscription {
                file: "profiles/team.json".into(),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    let req_304 = recorded.lock().unwrap()[1].clone();
    assert_eq!(
        req_304.headers.get("if-none-match").map(String::as_str),
        Some("\"etag-v1\"")
    );
    assert_eq!(
        req_304.headers.get("if-modified-since").map(String::as_str),
        Some("Wed, 01 Jan 2025 00:00:00 GMT")
    );
    let sub_304 = refreshed_304
        .files
        .iter()
        .find(|f| f.file == "profiles/team.json")
        .unwrap()
        .subscription
        .as_ref()
        .unwrap();
    assert_eq!(sub_304.last_updated_at, Some(first_updated));
    assert_eq!(sub_304.last_error, None);

    // 3. 200 OK with identical bytes deduplicates via SHA-256 (does not rewrite / bump last_updated_at).
    *mode.lock().unwrap() = "v1";
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let refreshed_same: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::RefreshConfigSubscription {
                file: "profiles/team.json".into(),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    let sub_same = refreshed_same
        .files
        .iter()
        .find(|f| f.file == "profiles/team.json")
        .unwrap()
        .subscription
        .as_ref()
        .unwrap();
    assert_eq!(sub_same.last_updated_at, Some(first_updated));

    // Identical bytes and a qualifying 304 must not invalidate outstanding drafts.
    assert_eq!(created.subscription_edits, refreshed_304.subscription_edits);
    assert_eq!(created.subscription_edits, refreshed_same.subscription_edits);

    // 4. Invalid JSON / non-object / 500 preserve local cache and redact URL query string from last_error.
    for bad in ["bad_json", "array", "500"] {
        *mode.lock().unwrap() = bad;
        let err = ref_server::api::handle(
            &hub,
            &conn,
            Request::RefreshConfigSubscription {
                file: "profiles/team.json".into(),
                cwd: None,
            },
        )
        .await
        .unwrap_err();
        assert!(!err.message.contains("super-secret"));
        assert!(!err.message.contains("boom"));
        assert_eq!(
            std::fs::read_to_string(cfg_dir.join("profiles/team.json")).unwrap(),
            v1_body
        );
    }

    let after_err: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::GetConfigFiles {
                file: Some("profiles/team.json".into()),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    let last_err = after_err
        .files
        .iter()
        .find(|f| f.file == "profiles/team.json")
        .unwrap()
        .subscription
        .as_ref()
        .unwrap()
        .last_error
        .clone()
        .unwrap();
    assert!(last_err.contains("500"));
    assert!(!last_err.contains("super-secret"));
    assert!(!last_err.contains("boom"));

    // 5. Metadata-only SetConfigSubscription with unchanged URL does NOT issue an HTTP request.
    let hits_before = hits.load(Ordering::SeqCst);
    let updated_meta: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::SetConfigSubscription {
                expected_revision: Some(revision(&after_err)),
                file: "profiles/team.json".into(),
                subscription: Some(sub_input(Some("Team Renamed"), sub_url.clone(), true, 15)),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), hits_before);
    let sub_meta = updated_meta
        .files
        .iter()
        .find(|f| f.file == "profiles/team.json")
        .unwrap();
    assert_eq!(sub_meta.label.as_deref(), Some("Team Renamed"));
    assert_eq!(sub_meta.subscription.as_ref().unwrap().interval_minutes, 15);

    // 6. Select subscribed profile and ReloadConfig: refreshes active subscription, merges warning on failure.
    let _ = call(
        &hub,
        &conn,
        Request::SelectConfigFile {
            file: "profiles/team.json".into(),
            cwd: None,
        },
    )
    .await;
    *mode.lock().unwrap() = "500";
    let _ = conn.out.drain();
    let reload_warn = call(&hub, &conn, Request::ReloadConfig { cwd: None }).await;
    let warn_list: Vec<String> = serde_json::from_value(reload_warn["warnings"].clone()).unwrap();
    assert!(warn_list.iter().any(|w| w.contains("500")));
    assert!(warn_list.iter().all(|w| !w.contains("boom")));
    let broadcast_has_warn = conn.out.drain().into_iter().any(|f| match f {
        ServerFrame::ConfigChanged { warnings } => warnings.iter().any(|w| w.contains("500")),
        _ => false,
    });
    assert!(
        broadcast_has_warn,
        "ConfigChanged should carry subscription warning"
    );

    // 7. Only explicit unlink removes the binding. Local edits preserve validators.
    let edited = r#"{"$name":"Edited Local","model":"p/local","proxy":"direct"}"#;
    let saved: ConfigFilesInfo = serde_json::from_value(
        call(&hub, &conn, save(&updated_meta, edited, vec![])).await,
    )
    .unwrap();
    assert_ne!(revision(&updated_meta), revision(&saved));
    assert_eq!(saved.parsed["model"], "p/local");
    let entry = saved.files.iter().find(|f| f.file == TEAM).unwrap();
    let sub = entry.subscription.as_ref().unwrap();
    assert_eq!(sub.interval_minutes, 15);
    assert_eq!(sub.last_updated_at, Some(first_updated));
    *mode.lock().unwrap() = "304";
    let _ = call(&hub, &conn, refresh()).await;
    let req = recorded.lock().unwrap().last().unwrap().clone();
    assert_eq!(req.headers["if-none-match"], "\"etag-v1\"");
    let unlinked: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::SetConfigSubscription {
                file: TEAM.into(),
                subscription: None,
                expected_revision: Some(revision(&saved)),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    assert!(unlinked.subscription_edits.is_none());
    assert_eq!(unlinked.raw_text, saved.raw_text);
    let manifest_raw: Value =
        serde_json::from_str(&std::fs::read_to_string(cfg_dir.join("profiles.json")).unwrap())
            .unwrap();
    assert!(manifest_raw.get("subscriptions").is_none());
    assert!(
        manifest_raw["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "profiles/team.json")
    );
    let state_raw: Value = serde_json::from_str(
        &std::fs::read_to_string(cfg_dir.join("subscriptions-state.json")).unwrap(),
    )
    .unwrap();
    assert!(state_raw.get("profiles/team.json").is_none());

    // ReloadConfig on now-unsubscribed active profile makes zero HTTP requests.
    let hits_before_local_reload = hits.load(Ordering::SeqCst);
    let _ = call(&hub, &conn, Request::ReloadConfig { cwd: None }).await;
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_local_reload);

    server.abort();
}

#[tokio::test]
async fn auto_update_refreshes_inactive_subscriptions_silently_without_reload_broadcast() {
    let body_v1 = "{\"$name\":\"Sub1\",\"model\":\"p/m1\"}\n".to_string();
    let body_v2 = "{\"$name\":\"Sub1\",\"model\":\"p/m2\"}\n".to_string();
    let current = Arc::new(Mutex::new(body_v1.clone()));
    let current_c = current.clone();
    let srv = start_http_server(Arc::new(move |_| {
        MockResp::ok_json(current_c.lock().unwrap().clone(), None, None)
    }))
    .await;
    let (base, _recorded, hits, server) = (srv.base, srv.recorded, srv.hits, srv.handle);
    let dir = temp_dir("sub-auto-update");
    let cfg_dir = dir.join("config");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(cfg_dir.join("ref.json"), "{\"$name\":\"Active Local\"}\n").unwrap();

    let hub = make_hub_with_cfg_dir(&dir, &cfg_dir);
    let conn = hello_conn(&hub);
    conn.lock().cwd = work.to_string_lossy().into_owned();

    // Create inactive subscribed profile with auto_update=true.
    let _ = call(
        &hub,
        &conn,
        Request::CreateConfigFile {
            label: None,
            clone_current: false,
            content: None,
            cwd: None,
            file: Some("team.json".into()),
            subscription: Some(sub_input(
                Some("Team Auto"),
                format!("{base}/team.json"),
                true,
                5,
            )),
        },
    )
    .await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Backdate last_checked_at so startup pass and periodic pass treat it as due.
    let state_path = cfg_dir.join("subscriptions-state.json");
    let mut states: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    states["team.json"]["last_checked_at"] = json!(ref_proto::now_ms() - 10 * 60 * 1000);
    std::fs::write(&state_path, serde_json::to_string_pretty(&states).unwrap()).unwrap();

    // Update remote body to v2 and run startup pass.
    *current.lock().unwrap() = body_v2.clone();
    let _ = conn.out.drain();
    ref_server::subscriptions::run_auto_update_pass(&hub, true).await;

    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read_to_string(cfg_dir.join("team.json")).unwrap(),
        body_v2
    );
    assert!(
        !conn
            .out
            .drain()
            .iter()
            .any(|f| matches!(f, ServerFrame::ConfigChanged { .. })),
        "background auto-update must NEVER broadcast ConfigChanged"
    );

    // Immediate periodic pass is skipped because interval (5m) has not elapsed yet.
    ref_server::subscriptions::run_auto_update_pass(&hub, false).await;
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // Backdate last_checked_at by 6 minutes -> periodic pass runs again.
    let mut states2: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    states2["team.json"]["last_checked_at"] = json!(ref_proto::now_ms() - 6 * 60 * 1000);
    std::fs::write(&state_path, serde_json::to_string_pretty(&states2).unwrap()).unwrap();
    ref_server::subscriptions::run_auto_update_pass(&hub, false).await;
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    // Mock hub: spawn_auto_update_loop is a strict no-op.
    let mut mock_opts = hub_options(Config::default(), &dir.join("mock-data"));
    mock_opts.config_dir = Some(cfg_dir.clone());
    mock_opts.is_mock = true;
    let mock_hub = ref_server::Hub::new(mock_opts);
    let mut states3: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    states3["team.json"]["last_checked_at"] = json!(0);
    std::fs::write(&state_path, serde_json::to_string_pretty(&states3).unwrap()).unwrap();
    ref_server::subscriptions::spawn_auto_update_loop(mock_hub.clone(), mock_hub.shutdown.clone());
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    server.abort();
}

#[tokio::test]
async fn external_profile_delete_never_removes_source_file_on_disk() {
    let dir = temp_dir("ext-profile");
    let cfg_dir = dir.join("config");
    let ext_dir = dir.join("external");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&ext_dir).unwrap();
    let ext_path = ext_dir.join("shared.json");
    let ext_content = "{\"$name\":\"Shared External\",\"model\":\"p/ext\"}\n";
    std::fs::write(&ext_path, ext_content).unwrap();

    let hub = make_hub_with_cfg_dir(&dir, &cfg_dir);
    let conn = hello_conn(&hub);
    conn.lock().cwd = work.to_string_lossy().into_owned();

    let ext_str = ext_path.to_string_lossy().into_owned();
    let selected: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::SelectConfigFile {
                file: ext_str.clone(),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    let ext_norm = ext_str.replace('\\', "/");
    assert_eq!(selected.selected_file, ext_norm);
    let ext_entry = selected.files.iter().find(|f| f.file == ext_norm).unwrap();
    assert!(ext_entry.is_external);
    assert!(ext_entry.active);

    // Deleting an external profile only unregisters it; the file on disk remains intact.
    let after_del: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::DeleteConfigFile {
                expected_revision: None,
                file: ext_str.clone(),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    assert!(!after_del.files.iter().any(|f| f.file == ext_norm));
    assert_eq!(std::fs::read_to_string(&ext_path).unwrap(), ext_content);
}

#[cfg(unix)]
#[tokio::test]
async fn bad_registered_symlink_warns_without_blocking_list_or_delete() {
    let dir = temp_dir("bad-symlink");
    let cfg_dir = dir.join("config");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(cfg_dir.join("profiles")).unwrap();
    std::fs::write(cfg_dir.join("ref.json"), "{\"$name\":\"Main\"}\n").unwrap();

    let outside = dir.join("outside.json");
    std::fs::write(&outside, "{\"$name\":\"Outside\"}\n").unwrap();
    let bad_link = cfg_dir.join("profiles/bad.json");
    std::os::unix::fs::symlink(&outside, &bad_link).unwrap();
    std::fs::write(
        cfg_dir.join("profiles.json"),
        "{\"files\":[\"profiles/bad.json\",\"../escape.json\"]}\n",
    )
    .unwrap();

    let hub = make_hub_with_cfg_dir(&dir, &cfg_dir);
    let conn = hello_conn(&hub);
    conn.lock().cwd = work.to_string_lossy().into_owned();

    let listed: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::GetConfigFiles {
                file: None,
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    assert_eq!(listed.selected_file, "ref.json");
    assert!(listed.files.iter().any(|f| f.file == "ref.json"));
    assert!(!listed.files.iter().any(|f| f.file == "profiles/bad.json"));
    let warnings = &listed.warnings;
    assert!(
        warnings.iter().any(|w| w.contains("profiles/bad.json")),
        "{warnings:?}"
    );
    assert!(
        warnings.iter().any(|w| w.contains("../escape.json")),
        "{warnings:?}"
    );

    // DeleteConfigFile safely unregisters the symlink entry without removing the symlink or target.
    let after_del: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::DeleteConfigFile {
                expected_revision: None,
                file: "profiles/bad.json".into(),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    assert!(
        !after_del
            .files
            .iter()
            .any(|f| f.file == "profiles/bad.json")
    );
    assert!(bad_link.symlink_metadata().is_ok());
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "{\"$name\":\"Outside\"}\n"
    );
    let manifest_raw = std::fs::read_to_string(cfg_dir.join("profiles.json")).unwrap();
    assert!(!manifest_raw.contains("profiles/bad.json"));
}

fn client(hub: &Arc<ref_server::Hub>) -> Arc<ref_server::hub::Conn> {
    let conn = hello_conn(hub);
    conn.lock().cwd = hub.opts.server_cwd.as_ref().unwrap().to_string_lossy().into_owned();
    conn
}

const TEAM: &str = "profiles/team.json";
const B1: &str = r#"{"retry":{"max_delay":1},"model":"p/a","x":null}"#;
const EDIT: &str = r#"{"retry":{"max_delay":9},"local":false,"x":null}"#;
const B2: &str = r#"{"retry":{"max_delay":2,"respect_headers":true},"model":"p/b","more":3}"#;

fn revision(info: &ConfigFilesInfo) -> String {
    info.subscription_edits.as_ref().unwrap().revision.clone()
}

fn save(info: &ConfigFilesInfo, content: &str, release_ids: Vec<String>) -> Request {
    Request::SaveConfigFile {
        file: info.selected_file.clone(),
        expected_revision: Some(revision(info)),
        content: content.into(),
        release_ids,
        cwd: None,
    }
}

fn refresh() -> Request {
    Request::RefreshConfigSubscription {
        file: TEAM.into(),
        cwd: None,
    }
}

fn get_team() -> Request {
    Request::GetConfigFiles {
        file: Some(TEAM.into()),
        cwd: None,
    }
}

fn create_team(base: &str) -> Request {
    Request::CreateConfigFile {
        label: None,
        clone_current: false,
        content: None,
        cwd: None,
        file: Some(TEAM.into()),
        subscription: Some(sub_input(None, format!("{base}/private-path"), false, 30)),
    }
}

fn preview(
    info: &ConfigFilesInfo,
    content: &str,
    release_ids: Vec<String>,
    target: ResetTarget,
) -> Request {
    Request::PreviewConfigReset {
        file: info.selected_file.clone(),
        expected_revision: revision(info),
        content: content.into(),
        release_ids,
        target,
    }
}

fn disk(dir: &std::path::Path) -> Vec<(Vec<u8>, std::time::SystemTime)> {
    [
        "profiles.json",
        "subscriptions-state.json",
        TEAM,
        "subscriptions.lock",
        "profiles/.ref-subscriptions.lock",
    ]
    .map(|file| {
        let path = dir.join(file);
        let mtime = path.metadata().unwrap().modified().unwrap();
        (std::fs::read(path).unwrap(), mtime)
    })
    .into()
}

#[tokio::test]
async fn preview_is_read_only_then_save_recomputes() {
    let current = Arc::new(Mutex::new(B1));
    let source = current.clone();
    let srv = start_http_server(Arc::new(move |_| {
        MockResp::ok_json(source.lock().unwrap().to_string(), Some("\"test\""), None)
    }))
    .await;
    let dir = temp_dir("sub-preview");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    let other = client(&hub);
    let _ = call(&hub, &conn, create_team(&srv.base)).await;
    let initial = info(call(&hub, &conn, get_team()).await);
    let _ = call(&hub, &conn, save(&initial, EDIT, vec![])).await;
    *current.lock().unwrap() = B2;
    let info: ConfigFilesInfo = serde_json::from_value(call(&hub, &conn, refresh()).await).unwrap();
    assert_eq!(
        info.parsed,
        json!({"retry":{"max_delay":9,"respect_headers":true},"local":false,"more":3})
    );
    let edits = info.subscription_edits.as_ref().unwrap();
    assert_eq!(edits.changes.len(), 3);
    let target = |key: &str| ResetTarget::Items {
        ids: vec![
            edits
                .changes
                .iter()
                .find(|c| c.path == [key])
                .unwrap()
                .id
                .clone()
                .unwrap(),
        ],
        draft_paths: vec![],
    };
    let before = disk(&cfg);
    let comments = format!("// unsaved comment\n{}", info.raw_text);
    let unchanged = call(&hub, &conn, save(&info, &comments, vec![])).await;
    assert_eq!(unchanged["raw_text"], info.raw_text);
    assert_eq!(unchanged["subscription_edits"]["revision"], revision(&info));
    assert!(before == disk(&cfg));
    for req in [
        save(&initial, EDIT, vec![]),
        save(&info, EDIT, vec!["invalid".into()]),
        Request::SaveConfigFile {
            file: "ref.json".into(),
            expected_revision: Some(revision(&info)),
            release_ids: vec![],
            content: EDIT.into(),
            cwd: None,
        },
        Request::SaveConfigFile {
            file: cfg.join(TEAM).to_string_lossy().into_owned(),
            expected_revision: None,
            release_ids: vec![],
            content: EDIT.into(),
            cwd: None,
        },
        Request::SaveConfigFile {
            file: TEAM.into(),
            expected_revision: None,
            release_ids: vec![],
            content: EDIT.into(),
            cwd: None,
        },
        preview(
            &info,
            EDIT,
            vec![],
            ResetTarget::Items {
                ids: vec![],
                draft_paths: vec![],
            },
        ),
    ] {
        assert!(ref_server::api::handle(&hub, &conn, req).await.is_err());
    }
    let first = preview(&info, &info.raw_text, vec![], target("model"));
    let model: ConfigResetPreview = serde_json::from_value(call(&hub, &conn, first).await).unwrap();
    assert_eq!(ref_config::parse_jsonc(&model.raw_text).unwrap()["model"], "p/b");
    let second = preview(&info, &model.raw_text, model.release_ids, target("local"));
    let local: ConfigResetPreview =
        serde_json::from_value(call(&hub, &conn, second).await).unwrap();
    let parsed = ref_config::parse_jsonc(&local.raw_text).unwrap();
    assert!(parsed.get("local").is_none());
    assert_eq!(parsed["retry"]["max_delay"], 9);
    assert_eq!(local.release_ids.len(), 2);
    let all = preview(&info, &local.raw_text, local.release_ids, ResetTarget::All);
    let reset: ConfigResetPreview = serde_json::from_value(call(&hub, &conn, all).await).unwrap();
    assert_eq!(reset.raw_text, B2);
    assert_eq!(reset.release_ids.len(), 3);
    assert_eq!(reset.revision, revision(&info));
    let observed: ConfigFilesInfo =
        serde_json::from_value(call(&hub, &other, get_team()).await).unwrap();
    assert_eq!(observed.raw_text, info.raw_text);
    assert_eq!(observed.subscription_edits, info.subscription_edits);
    assert!(before == disk(&cfg));
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    let draft = reset.raw_text.replace(":2", ":7");
    let request = save(&info, &draft, reset.release_ids);
    let saved: ConfigFilesInfo = serde_json::from_value(call(&hub, &conn, request).await).unwrap();
    assert_eq!(saved.parsed["retry"]["max_delay"], 7);
    assert_eq!(saved.subscription_edits.as_ref().unwrap().changes.len(), 1);
    assert_ne!(revision(&info), revision(&saved));
    for client in [&conn, &other] {
        assert!(client.out.drain().iter().all(|f| !matches!(f, ServerFrame::ConfigChanged { .. })));
    }
    // Neither a missing file nor an out-of-band edit is a cache miss to heal with a GET.
    std::fs::write(cfg.join(TEAM), b"{\"external\":true}").unwrap();
    for req in [save(&saved, EDIT, vec![]), refresh()] {
        assert!(ref_server::api::handle(&hub, &conn, req).await.is_err());
    }
    assert_eq!(std::fs::read(cfg.join(TEAM)).unwrap(), b"{\"external\":true}");
    std::fs::remove_file(cfg.join(TEAM)).unwrap();
    assert!(ref_server::api::handle(&hub, &conn, refresh()).await.is_err());
    assert!(!cfg.join(TEAM).exists());
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    srv.handle.abort();
}

fn info(result: Value) -> ConfigFilesInfo {
    serde_json::from_value(result).unwrap()
}

fn reset_all(info: &ConfigFilesInfo) -> Request {
    preview(info, &info.raw_text, vec![], ResetTarget::All)
}

fn set_url(info: &ConfigFilesInfo, url: String) -> Request {
    Request::SetConfigSubscription {
        file: TEAM.into(),
        expected_revision: Some(revision(info)),
        subscription: Some(sub_input(None, url, false, 30)),
        cwd: None,
    }
}

fn team_state(cfg: &std::path::Path) -> Value {
    let bytes = std::fs::read(cfg.join("subscriptions-state.json")).unwrap();
    serde_json::from_slice::<Value>(&bytes).unwrap()[TEAM].clone()
}

fn assert_preserved(old: &Value, current: &Value) {
    for field in ["etag", "last_modified", "last_updated_at", "content_sha256"] {
        assert_eq!(old[field], current[field]);
    }
    for field in ["binding", "base", "patch", "effective_sha256"] {
        assert_eq!(old["record"][field], current["record"][field]);
    }
}

#[tokio::test]
async fn conflict_keeps_effective_and_redacts() {
    let reply = Arc::new(Mutex::new(MockResp::ok_json(B1.into(), Some("\"v1\""), None)));
    let source = reply.clone();
    let srv = start_http_server(Arc::new(move |_| source.lock().unwrap().clone())).await;
    let dir = temp_dir("sub-conflict");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    let original = info(call(&hub, &conn, create_team(&srv.base)).await);
    let edited = info(call(&hub, &conn, save(&original, EDIT, vec![])).await);
    let replace = set_url(&edited, format!("{}/other", srv.base));
    assert!(ref_server::api::handle(&hub, &conn, replace).await.is_err());
    assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
    let previous = team_state(&cfg);
    let candidate = r#"{"retry":"remote-sentinel","model":"p/b","new":123}"#;
    *reply.lock().unwrap() = MockResp::ok_json(candidate.into(), Some("\"v2\""), None);
    let err = ref_server::api::handle(&hub, &conn, refresh()).await.unwrap_err();
    assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_CONFLICT));
    assert!(!err.message.contains("sentinel"));
    assert!(!err.message.contains("private-path"));
    let conflict = info(call(&hub, &conn, get_team()).await);
    assert_preserved(&previous, &team_state(&cfg));
    assert_eq!(conflict.raw_text, edited.raw_text);
    assert_ne!(revision(&conflict), revision(&edited));
    let edits = conflict.subscription_edits.as_ref().unwrap();
    assert_eq!(edits.status, EditStatus::Conflict);
    let blocked: Vec<_> = edits.changes.iter().filter(|c| c.blocked).collect();
    assert_eq!(blocked.len(), 1);
    let target = ResetTarget::Items {
        ids: vec![blocked[0].id.clone().unwrap()],
        draft_paths: vec![],
    };
    let req = preview(&conflict, &conflict.raw_text, vec![], target);
    let drafted: ConfigResetPreview = serde_json::from_value(call(&hub, &conn, req).await).unwrap();
    assert_eq!(
        ref_config::parse_jsonc(&drafted.raw_text).unwrap(),
        json!({"retry":"remote-sentinel","local":false,"new":123})
    );
    // No validator for a conflict. An unsolicited 304, an oversize download,
    // malformed JSON and an error body cannot clear or replace the candidate.
    for bad in [
        MockResp::not_modified(),
        MockResp::ok_json(" ".repeat(2 * 1024 * 1024 + 1), None, None),
        MockResp::ok_json("{sentinel".into(), None, None),
        MockResp::error(403, "Forbidden", "body-sentinel"),
    ] {
        *reply.lock().unwrap() = bad;
        let err = ref_server::api::handle(&hub, &conn, refresh()).await.unwrap_err();
        assert!(!err.message.contains("sentinel"));
        let got = info(call(&hub, &conn, get_team()).await);
        assert_eq!(got.subscription_edits, conflict.subscription_edits);
        assert_eq!(got.raw_text, edited.raw_text);
        let req = srv.recorded.lock().unwrap().last().unwrap().clone();
        assert!(!req.headers.contains_key("if-none-match"));
        assert!(!req.headers.contains_key("if-modified-since"));
    }
    let next = r#"{"retry":"newest","model":"p/c","new":456}"#;
    *reply.lock().unwrap() = MockResp::ok_json(next.into(), Some("\"v3\""), None);
    assert!(ref_server::api::handle(&hub, &conn, refresh()).await.is_err());
    let stale = save(&conflict, &drafted.raw_text, drafted.release_ids);
    let err = ref_server::api::handle(&hub, &conn, stale).await.unwrap_err();
    assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_STALE));
    let latest = info(call(&hub, &conn, get_team()).await);
    let reset = call(&hub, &conn, reset_all(&latest)).await;
    let reset: ConfigResetPreview = serde_json::from_value(reset).unwrap();
    assert_eq!(reset.raw_text, next);
    let delete_again = r#"{"retry":"newest","new":456,"added":false}"#;
    let request = save(&latest, delete_again, reset.release_ids);
    let resolved = info(call(&hub, &conn, request).await);
    let edits = resolved.subscription_edits.unwrap();
    assert_eq!(edits.status, EditStatus::Ready);
    assert_eq!(edits.changes.len(), 2);
    *reply.lock().unwrap() = MockResp::not_modified();
    let _ = call(&hub, &conn, refresh()).await;
    let req = srv.recorded.lock().unwrap().last().unwrap().clone();
    assert_eq!(req.headers["if-none-match"], "\"v3\"");
    srv.handle.abort();
}

// Let the test independently release each response, even out of arrival order.
type Respond = tokio::sync::oneshot::Sender<MockResp>;

async fn concurrent_http() -> (
    String,
    tokio::sync::mpsc::UnboundedReceiver<Respond>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                if read_http_req(&mut sock).await.is_some() {
                    let (reply, wait) = tokio::sync::oneshot::channel();
                    if tx.send(reply).is_ok() && let Ok(resp) = wait.await {
                        respond(&mut sock, resp).await;
                    }
                }
            });
        }
    });
    (base, rx, task)
}

async fn arrived(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Respond>) -> Respond {
    tokio::time::timeout(TIMEOUT, rx.recv()).await.unwrap().unwrap()
}

fn dispatch(
    hub: &Arc<ref_server::Hub>,
    req: Request,
) -> tokio::task::JoinHandle<Result<Value, ref_server::api::ApiError>> {
    let hub = hub.clone();
    tokio::spawn(async move { ref_server::api::handle(&hub, &client(&hub), req).await })
}

#[tokio::test]
async fn refresh_races_and_reset() {
    let (base, mut rx, server) = concurrent_http().await;
    let dir = temp_dir("sub-races");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let other = make_hub_with_cfg_dir(&dir.join("other"), &cfg);
    let conn = client(&hub);
    let ok = |raw: &str| MockResp::ok_json(raw.into(), Some("\"valid\""), None);
    let create = dispatch(&hub, create_team(&base));
    arrived(&mut rx).await.send(ok(r#"{"a":1}"#)).unwrap();
    let initial = info(create.await.unwrap().unwrap());
    // A different binding can change the manifest and table during a refresh.
    let pending = dispatch(&hub, refresh());
    let response = arrived(&mut rx).await;
    let another = dispatch(&other, create_at(&base, "other.json"));
    arrived(&mut rx).await.send(ok(B1)).unwrap();
    another.await.unwrap().unwrap();
    response.send(MockResp::not_modified()).unwrap();
    let unchanged = info(pending.await.unwrap().unwrap());
    assert_eq!(revision(&initial), revision(&unchanged));
    let pending = dispatch(&other, refresh());
    let late = arrived(&mut rx).await;
    let saved = info(call(&hub, &conn, save(&initial, r#"{"a":9}"#, vec![])).await);
    let before = disk(&cfg);
    late.send(ok(r#"{"a":2}"#)).unwrap();
    assert!(pending.await.unwrap().is_err());
    assert!(before == disk(&cfg));

    for stale in [
        ok(r#"{"a":0}"#),
        MockResp::not_modified(),
        MockResp::error(500, "Error", "sentinel"),
    ] {
        let pending = dispatch(&hub, refresh());
        let late = arrived(&mut rx).await;
        let fresh = dispatch(&other, refresh());
        arrived(&mut rx).await.send(ok(r#"{"a":9}"#)).unwrap();
        let latest = info(fresh.await.unwrap().unwrap());
        assert_ne!(revision(&saved), revision(&latest));
        assert_eq!(latest.parsed, saved.parsed);
        let before = disk(&cfg);
        late.send(stale).unwrap();
        assert!(pending.await.unwrap().is_err());
        assert!(before == disk(&cfg));
    }
    let pinned = info(call(&hub, &conn, get_team()).await);
    let before_preview = disk(&cfg);
    let preview = call(&hub, &conn, reset_all(&pinned)).await;
    assert!(before_preview == disk(&cfg));
    let reset: ConfigResetPreview = serde_json::from_value(preview).unwrap();
    assert_eq!(reset.raw_text, pinned.raw_text);
    assert_eq!(reset.release_ids.len(), 1);
    let request = save(&pinned, &reset.raw_text, reset.release_ids);
    let released = info(call(&hub, &conn, request).await);
    assert_ne!(revision(&pinned), revision(&released));
    assert!(released.subscription_edits.as_ref().unwrap().changes.is_empty());
    let fresh = dispatch(&other, refresh());
    arrived(&mut rx).await.send(ok(r#"{"a":10}"#)).unwrap();
    let latest = info(fresh.await.unwrap().unwrap());
    assert_eq!(latest.parsed["a"], 10);

    // Even the same URL and bytes are not the same binding after A -> B -> A.
    let pending = dispatch(&hub, refresh());
    let late = arrived(&mut rx).await;
    let mut current = latest.clone();
    for path in ["another", "private-path"] {
        let replace = dispatch(&other, set_url(&current, format!("{base}/{path}")));
        arrived(&mut rx).await.send(ok(r#"{"a":10}"#)).unwrap();
        current = info(replace.await.unwrap().unwrap());
    }
    assert_ne!(revision(&current), revision(&latest));
    let before = disk(&cfg);
    late.send(ok(B1)).unwrap();
    assert!(pending.await.unwrap().is_err());
    assert!(before == disk(&cfg));
    let pending = dispatch(&other, refresh());
    let late = arrived(&mut rx).await;
    let delete = Request::DeleteConfigFile {
        file: TEAM.into(),
        expected_revision: Some(revision(&current)),
        cwd: None,
    };
    let _ = call(&hub, &conn, delete).await;
    let create = dispatch(&hub, create_team(&base));
    arrived(&mut rx).await.send(ok(B1)).unwrap();
    let _ = create.await.unwrap().unwrap();
    let before = disk(&cfg);
    late.send(ok(B2)).unwrap();
    assert!(pending.await.unwrap().is_err());
    assert!(before == disk(&cfg));
    server.abort();
}

#[tokio::test]
async fn reload_and_updater_read_effective() {
    use ref_config::{ProxyConfig, UpdateCheckMode};
    let raw = json!({
        "proxy":"direct", "model":"p/a",
        "provider":{"p":{"api":"chat","models":{"a":{},"b":{}}}},
        "update":{"check":"off","prerelease":false,"auto_download":false}
    });
    let mut local = raw.clone();
    local["model"] = json!("p/b");
    local["update"] = json!({"check":"manual","prerelease":true,"auto_download":true});
    let srv = start_http_server(Arc::new(move |_| {
        MockResp::ok_json(raw.to_string(), None, None)
    }))
    .await;
    let dir = temp_dir("sub-updater");
    let cfg = dir.join("config");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    conn.lock().cwd = work.to_string_lossy().into_owned();
    let original = info(call(&hub, &conn, create_team(&srv.base)).await);
    let select = Request::SelectConfigFile {
        file: TEAM.into(),
        cwd: None,
    };
    let _ = call(&hub, &conn, select).await;
    let live = session(&hub, &work, "existing", BUILD).await;
    let req = save(&original, &local.to_string(), vec![]);
    let saved = info(call(&hub, &conn, req).await);
    let disk_before = disk(&cfg);
    let _ = call(&hub, &conn, reset_all(&saved)).await;
    assert!(disk_before == disk(&cfg));
    assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
    assert_eq!(live.info().model.key(), "p/a");
    let new = session(&hub, &work, "new", BUILD).await;
    assert_eq!(new.info().model.key(), "p/b");
    let _ = call(&hub, &conn, Request::ReloadConfig { cwd: None }).await;
    assert_eq!(live.info().model.key(), "p/b");
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    srv.handle.abort();

    // A second Hub reads the committed generation, not the reset draft. Stop
    // the manual check at its loader boundary before any outbound update I/O.
    let mut opts = hub_options(Config::default(), &dir.join("restart"));
    opts.config_dir = Some(cfg.clone());
    opts.server_cwd = Some(work.clone());
    let (tx, mut reads) = tokio::sync::mpsc::unbounded_channel();
    opts.config_loader = Arc::new(move |cwd| {
        let mut config = ref_config::load_in(
            None,
            std::slice::from_ref(&cfg),
            Some(&work),
            cwd,
            &|_| None,
        );
        let (resume, wait) = std::sync::mpsc::channel::<()>();
        tx.send((config.proxy.clone(), config.update.clone(), resume)).unwrap();
        wait.recv_timeout(TIMEOUT).expect("test releases loader");
        config.update.check = UpdateCheckMode::Manual;
        config
    });
    let restarted = ref_server::Hub::new(opts);
    ref_server::update::spawn_startup_check(restarted.clone());
    let assert_read = |proxy, update: ref_config::UpdateConfig| {
        assert_eq!(proxy, ProxyConfig::Direct);
        assert_eq!(update.check, UpdateCheckMode::Manual);
        assert!(update.prerelease && update.auto_download);
    };
    let (proxy, update, resume) = tokio::time::timeout(TIMEOUT, reads.recv())
        .await
        .unwrap()
        .unwrap();
    resume.send(()).unwrap();
    assert_read(proxy, update);
    let manual = dispatch(
        &restarted,
        Request::CheckUpdate {
            force: Some(true),
            include_prerelease: None,
        },
    );
    let (proxy, update, resume) = tokio::time::timeout(TIMEOUT, reads.recv())
        .await
        .unwrap()
        .unwrap();
    manual.abort();
    assert!(manual.await.unwrap_err().is_cancelled());
    resume.send(()).unwrap();
    assert_read(proxy, update);
}

#[tokio::test]
async fn subscription_redirect_trust_and_missing_lock_fail_closed() {
    let sink = start_http_server(Arc::new(|_| MockResp::ok_json(B2.into(), None, None))).await;
    let location = format!("{}/other-sentinel", sink.base);
    let reply = Arc::new(Mutex::new(MockResp::ok_json(B1.into(), Some("\"v1\""), None)));
    let source = reply.clone();
    let srv = start_http_server(Arc::new(move |_| source.lock().unwrap().clone())).await;
    let dir = temp_dir("sub-redirect");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    let mut create = create_team(&srv.base);
    if let Request::CreateConfigFile { file, .. } = &mut create {
        *file = None;
    }
    let created = info(call(&hub, &conn, create).await);
    assert_eq!(created.selected_file, "subscription.json");
    let refresh = || Request::RefreshConfigSubscription {
        file: created.selected_file.clone(),
        cwd: None,
    };
    let mut redirect = MockResp::error(302, "Found", "body-sentinel");
    redirect.headers.push(("Location".into(), location));
    *reply.lock().unwrap() = redirect;
    let err = ref_server::api::handle(&hub, &conn, refresh()).await.unwrap_err();
    assert!(!err.message.contains("sentinel"));
    assert_eq!(sink.hits.load(Ordering::SeqCst), 0);
    *reply.lock().unwrap() = MockResp::ok_json(r#"{"proxy":"direct"}"#.into(), None, None);
    let err = ref_server::api::handle(&hub, &conn, refresh()).await.unwrap_err();
    assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_TRUST_REQUIRED));
    let get = Request::GetConfigFiles {
        file: Some(created.selected_file.clone()),
        cwd: None,
    };
    let held = info(call(&hub, &conn, get).await);
    assert_eq!(held.raw_text, B1);
    assert_eq!(held.subscription_edits.as_ref().unwrap().status, EditStatus::TrustRequired);
    let err = ref_server::api::handle(&hub, &conn, reset_all(&held)).await.unwrap_err();
    assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_TRUST_REQUIRED));
    let lock = cfg.join("subscriptions.lock");
    std::fs::remove_file(&lock).unwrap();
    assert!(ref_server::api::handle(&hub, &conn, reset_all(&held)).await.is_err());
    assert!(!lock.exists());
    assert_eq!(srv.hits.load(Ordering::SeqCst), 3);
    srv.handle.abort();
    sink.handle.abort();
}

#[tokio::test]
async fn create_and_initial_bind_recheck_the_file_after_http() {
    let (base, mut rx, server) = concurrent_http().await;
    let dir = temp_dir("sub-initial");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let create = dispatch(&hub, create_team(&base));
    let request = arrived(&mut rx).await;
    std::fs::create_dir_all(cfg.join("profiles")).unwrap();
    std::fs::write(cfg.join(TEAM), B1).unwrap();
    request.send(MockResp::ok_json(B2.into(), None, None)).unwrap();
    assert_eq!(create.await.unwrap().unwrap_err().code, Some(ref_proto::ERR_CONFIG_STALE));
    let bind = Request::SetConfigSubscription {
        file: TEAM.into(),
        expected_revision: None,
        subscription: Some(sub_input(None, base.clone(), false, 30)),
        cwd: None,
    };
    let binding = dispatch(&hub, bind);
    let request = arrived(&mut rx).await;
    std::fs::write(cfg.join(TEAM), EDIT).unwrap();
    request.send(MockResp::ok_json(B2.into(), None, None)).unwrap();
    assert_eq!(binding.await.unwrap().unwrap_err().code, Some(ref_proto::ERR_CONFIG_STALE));
    assert_eq!(std::fs::read_to_string(cfg.join(TEAM)).unwrap(), EDIT);
    assert!(!cfg.join("profiles.json").exists());
    assert!(!cfg.join("subscriptions-state.json").exists());

    // Deleting an external reference leaves the file and its identity intact.
    let external = dir.join("external.json");
    let file = external.to_string_lossy().into_owned();
    let other = make_hub_with_cfg_dir(&dir.join("other"), &cfg);
    for response in [
        MockResp::ok_json(B2.into(), None, None),
        MockResp::not_modified(),
        MockResp::error(500, "Error", "sentinel"),
    ] {
        let register = Request::SaveConfigFile {
            file: file.clone(),
            content: B1.into(),
            expected_revision: None,
            release_ids: vec![],
            cwd: None,
        };
        dispatch(&other, register).await.unwrap().unwrap();
        let before = external.metadata().unwrap();
        let binding = dispatch(&hub, bind_at(&base, &file));
        let request = arrived(&mut rx).await;
        let remove = Request::DeleteConfigFile {
            file: file.clone(),
            expected_revision: None,
            cwd: None,
        };
        dispatch(&other, remove).await.unwrap().unwrap();
        request.send(response).unwrap();
        assert_eq!(
            binding.await.unwrap().unwrap_err().code,
            Some(ref_proto::ERR_CONFIG_STALE)
        );
        assert_eq!(std::fs::read_to_string(&external).unwrap(), B1);
        let after = external.metadata().unwrap();
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
        assert_eq!(before.permissions(), after.permissions());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(before.ino(), after.ino());
        }
        assert!(!cfg.join("profiles.json").exists());
        assert!(!cfg.join("subscriptions-state.json").exists());
    }
    // Same bytes but a different live object are detectable today. This
    // does not claim to detect a full ABA that restores the original object.
    let replace = || Request::SaveConfigFile {
        file: TEAM.into(),
        content: EDIT.into(),
        expected_revision: None,
        release_ids: vec![],
        cwd: None,
    };
    dispatch(&other, replace()).await.unwrap().unwrap();
    for response in [
        MockResp::ok_json(B2.into(), None, None),
        MockResp::not_modified(),
        MockResp::error(500, "Error", "sentinel"),
    ] {
        let binding = dispatch(&hub, bind_at(&base, TEAM));
        let request = arrived(&mut rx).await;
        let path = cfg.join(TEAM);
        let pinned = std::fs::File::open(&path).unwrap();
        dispatch(&other, replace()).await.unwrap().unwrap();
        let before = std::fs::read(cfg.join("profiles.json")).unwrap();
        request.send(response).unwrap();
        assert_eq!(binding.await.unwrap().unwrap_err().code, Some(ref_proto::ERR_CONFIG_STALE));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), EDIT);
        assert_eq!(std::fs::read(cfg.join("profiles.json")).unwrap(), before);
        assert!(!cfg.join("subscriptions-state.json").exists());
        drop(pinned);
    }
    server.abort();
}

fn create_at(base: &str, file: &str) -> Request {
    Request::CreateConfigFile {
        label: None,
        clone_current: false,
        content: None,
        cwd: None,
        file: Some(file.into()),
        subscription: Some(sub_input(None, base.into(), false, 30)),
    }
}

fn bind_at(base: &str, file: &str) -> Request {
    Request::SetConfigSubscription {
        file: file.into(),
        expected_revision: None,
        subscription: Some(sub_input(None, base.into(), false, 30)),
        cwd: None,
    }
}

fn get_active() -> Request {
    Request::GetConfigFiles {
        file: None,
        cwd: None,
    }
}

#[tokio::test]
async fn reserved_parent_never_created() {
    let srv = start_http_server(Arc::new(|_| MockResp::ok_json(B1.into(), None, None))).await;
    let dir = temp_dir("reserved-parent");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    for reserved in [
        "profiles.json",
        "subscriptions.txn",
        "subscriptions-state.json",
        "nested/UPDATE-CHECK.JSON",
        "nested/.ref-subscriptions.private",
    ] {
        let parent = cfg.join(reserved);
        let file = parent.join("a.json").to_string_lossy().into_owned();
        for request in [
            create_at(&srv.base, &file),
            bind_at(&srv.base, &file),
            Request::SaveConfigFile {
                file: file.clone(),
                expected_revision: None,
                release_ids: vec![],
                content: B1.into(),
                cwd: None,
            },
        ] {
            assert!(ref_server::api::handle(&hub, &conn, request).await.is_err());
            assert!(!parent.exists());
            assert_eq!(srv.hits.load(Ordering::SeqCst), 0);
        }
    }
    let created = info(call(&hub, &conn, create_team(&srv.base)).await);
    assert_eq!(created.raw_text, B1);
    assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
    let outside = dir.join("profiles.json/a.json");
    let save = Request::SaveConfigFile {
        file: outside.to_string_lossy().into_owned(),
        expected_revision: None,
        release_ids: vec![],
        content: B2.into(),
        cwd: None,
    };
    let _ = call(&hub, &conn, save).await;
    assert_eq!(std::fs::read_to_string(outside).unwrap(), B2);
    srv.handle.abort();
}

#[tokio::test]
async fn active_alias_roundtrip() {
    let srv = start_http_server(Arc::new(|_| MockResp::ok_json(B1.into(), None, None))).await;
    for (name, external) in [("ref.json", true), ("team.json", true), ("team.json", false)] {
        let dir = temp_dir("active-alias");
        let cfg = dir.join("config");
        let hub = make_hub_with_cfg_dir(&dir, &cfg);
        let conn = client(&hub);
        let absolute = cfg.join(name).to_string_lossy().replace('\\', "/");
        let (file, alias) = if external {
            (absolute.as_str(), name)
        } else {
            (name, absolute.as_str())
        };
        let created = info(call(&hub, &conn, create_at(&srv.base, file)).await);
        let path = cfg.join("profiles.json");
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        if name != "ref.json" {
            // An existing deployment may already have active under the other spelling.
            manifest["active"] = json!(alias);
            std::fs::write(&path, manifest.to_string()).unwrap();
        }
        std::fs::write(cfg.join("ref.jsonc"), "{}").unwrap();
        let active = info(call(&hub, &conn, get_active()).await);
        assert_eq!(active.selected_file, file);
        assert_eq!(active.has_jsonc_override, name == "ref.json");
        assert_eq!(revision(&active), revision(&created));
        let clone = Request::CreateConfigFile {
            file: Some("copy.json".into()),
            clone_current: true,
            content: None,
            label: None,
            subscription: None,
            cwd: None,
        };
        let copied = info(call(&hub, &conn, clone).await);
        assert_eq!(copied.parsed, active.parsed);
        assert_eq!(copied.files.iter().filter(|f| f.active).count(), 1);
        assert_eq!(copied.files[0].file, file);
        assert_eq!(copied.files[0].is_external, external);
        assert!(!copied.files.iter().any(|f| f.file == alias));
        let hits = srv.hits.load(Ordering::SeqCst);
        let _ = call(&hub, &conn, Request::ReloadConfig { cwd: None }).await;
        assert_eq!(srv.hits.load(Ordering::SeqCst), hits + 1);
        let overwrite = Request::SaveConfigFile {
            file: alias.into(),
            expected_revision: None,
            content: B2.into(),
            release_ids: vec![],
            cwd: None,
        };
        assert!(ref_server::api::handle(&hub, &conn, overwrite).await.is_err());
        let mut ambiguous = manifest.clone();
        let mut duplicate = manifest["subscriptions"][0].clone();
        duplicate["file"] = json!(alias);
        ambiguous["subscriptions"].as_array_mut().unwrap().push(duplicate);
        std::fs::write(&path, ambiguous.to_string()).unwrap();
        let overwrite = save(&active, EDIT, vec![]);
        for req in [get_active(), overwrite] {
            assert!(ref_server::api::handle(&hub, &conn, req).await.is_err());
        }
        assert_eq!(std::fs::read_to_string(cfg.join(name)).unwrap(), B1);
        assert_eq!(srv.hits.load(Ordering::SeqCst), hits + 1);
        std::fs::write(&path, manifest.to_string()).unwrap();
        let delete = Request::DeleteConfigFile {
            file: file.into(),
            expected_revision: Some(revision(&active)),
            cwd: None,
        };
        let deleted = info(call(&hub, &conn, delete).await);
        assert_ne!(deleted.selected_file, file);
        assert_ne!(deleted.selected_file, alias);
        assert_eq!(cfg.join(name).exists(), external);
        if external {
            assert_eq!(std::fs::read_to_string(cfg.join(name)).unwrap(), B1);
        }
    }

    for external in [false, true] {
        let dir = temp_dir("new-alias");
        let cfg = dir.join("config");
        let hub = make_hub_with_cfg_dir(&dir, &cfg);
        let conn = client(&hub);
        let absolute = cfg.join("team.json").to_string_lossy().into_owned();
        let (registered, alias) = if external {
            (absolute.as_str(), "team.json")
        } else {
            ("team.json", absolute.as_str())
        };
        let local = Request::SaveConfigFile {
            file: registered.into(),
            expected_revision: None,
            content: B1.into(),
            release_ids: vec![],
            cwd: None,
        };
        let _ = call(&hub, &conn, local).await;
        let select = Request::SelectConfigFile {
            file: registered.into(),
            cwd: None,
        };
        let _ = call(&hub, &conn, select).await;
        let hits = srv.hits.load(Ordering::SeqCst);
        let req = bind_at(&srv.base, alias);
        assert!(ref_server::api::handle(&hub, &conn, req).await.is_err());
        assert_eq!(srv.hits.load(Ordering::SeqCst), hits);
        assert_eq!(std::fs::read_to_string(cfg.join("team.json")).unwrap(), B1);
        assert!(!cfg.join("subscriptions-state.json").exists());
    }
    srv.handle.abort();
}

#[tokio::test]
async fn delete_checks_fallback_before_mutating() {
    let srv = start_http_server(Arc::new(|_| MockResp::ok_json(B1.into(), None, None))).await;
    let dir = temp_dir("delete-fallback");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    let _ = call(&hub, &conn, create_at(&srv.base, "ref.json")).await;
    let select = |file: &str| Request::SelectConfigFile {
        file: file.into(),
        cwd: None,
    };
    let delete = |file: &str| Request::DeleteConfigFile {
        file: file.into(),
        expected_revision: None,
        cwd: None,
    };
    std::fs::write(cfg.join("first.json"), B1).unwrap();
    std::fs::write(cfg.join("second.json"), B2).unwrap();
    let _ = call(&hub, &conn, select("first.json")).await;
    std::fs::write(cfg.join("ref.json"), EDIT).unwrap();
    let req = select("ref.json");
    assert!(ref_server::api::handle(&hub, &conn, req).await.is_err());
    let view = info(call(&hub, &conn, delete("first.json")).await);
    assert_eq!(view.selected_file, "second.json");
    assert_eq!(view.raw_text, B2);
    let before = std::fs::read(cfg.join("profiles.json")).unwrap();
    let remove = || ref_server::api::handle(&hub, &conn, delete("second.json"));
    let err = remove().await.unwrap_err();
    assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_UNAVAILABLE));
    std::fs::write(cfg.join("subscriptions.txn"), "{").unwrap();
    let err = remove().await.unwrap_err();
    assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_COMMIT_UNKNOWN));
    assert_eq!(std::fs::read(cfg.join("profiles.json")).unwrap(), before);
    assert_eq!(std::fs::read_to_string(cfg.join("second.json")).unwrap(), B2);
    assert_eq!(std::fs::read_to_string(cfg.join("ref.json")).unwrap(), EDIT);
    assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
    srv.handle.abort();
}

fn hold_parent(dir: &std::path::Path) -> std::fs::File {
    let mut opts = std::fs::File::options();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(dir.join(".ref-subscriptions.lock")).unwrap();
    file.try_lock().unwrap();
    file
}

#[tokio::test]
async fn candidate_generation_is_a_commit_dependency() {
    let srv = start_http_server(Arc::new(|_| MockResp::ok_json(B1.into(), None, None))).await;
    for slot in ["external", "same", "default", "empty"] {
        let dir = temp_dir("candidate-generation");
        let cfg = dir.join("config");
        let hub = make_hub_with_cfg_dir(&dir, &cfg);
        let conn = client(&hub);
        let old = info(call(&hub, &conn, create_team(&srv.base)).await);
        let _ = call(&hub, &conn, Request::SelectConfigFile { file: TEAM.into(), cwd: None }).await;
        let shared = dir.join("shared");
        std::fs::create_dir(&shared).unwrap();
        let (q, parent) = match slot {
            "external" => (shared.join("q.json").to_string_lossy().replace('\\', "/"), shared),
            "same" => ("profiles/q.json".to_string(), cfg.join("profiles")),
            _ => ("ref.json".to_string(), cfg.clone()),
        };
        if slot != "empty" {
            let save_q = Request::SaveConfigFile {
                file: q.clone(),
                content: B2.into(),
                expected_revision: None,
                release_ids: vec![],
                cwd: None,
            };
            let _ = call(&hub, &conn, save_q).await;
        }
        if slot == "default" {
            std::fs::write(cfg.join("ref.jsonc"), B1).unwrap();
        }
        let remove = || Request::DeleteConfigFile {
            file: TEAM.into(),
            expected_revision: Some(revision(&old)),
            cwd: None,
        };
        let before = disk(&cfg);
        let pending = hold_parent(&parent);
        let err = ref_server::api::handle(&hub, &conn, remove()).await.unwrap_err();
        assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_UNAVAILABLE), "{slot}");
        drop(pending);
        assert!(before == disk(&cfg));
        assert!(!cfg.join("subscriptions.txn").exists());
        let result = info(call(&hub, &conn, remove()).await);
        assert_eq!(result.selected_file, q);
        assert_eq!(result.has_jsonc_override, slot == "default");
        assert_eq!(result.files[0].exists, slot != "empty");
        assert!(!cfg.join(TEAM).exists());
    }
    srv.handle.abort();

    // The two roots discover the same parents in opposite order.
    let dir = temp_dir("reverse-parents");
    let mut targets = Vec::new();
    for name in ["one", "two"] {
        let parent = dir.join(name);
        std::fs::create_dir(&parent).unwrap();
        drop(hold_parent(&parent));
        let path = parent.join("q.json");
        std::fs::write(&path, B1).unwrap();
        targets.push(path.to_string_lossy().replace('\\', "/"));
    }
    let make = |index: usize| {
        let root = dir.join(format!("root-{index}"));
        let cfg = root.join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let manifest = json!({"active":targets[index],"files":targets});
        std::fs::write(cfg.join("profiles.json"), manifest.to_string()).unwrap();
        make_hub_with_cfg_dir(&root, &cfg)
    };
    let a = make(0);
    let b = make(1);
    let select = |index: usize| Request::SelectConfigFile {
        file: targets[index].clone(),
        cwd: None,
    };
    let (left, right) = tokio::time::timeout(TIMEOUT, async {
        tokio::join!(dispatch(&a, select(1)), dispatch(&b, select(0)))
    }).await.unwrap();
    for (result, target) in [(left, &targets[1]), (right, &targets[0])] {
        let view = info(result.unwrap().unwrap());
        assert_eq!(&view.selected_file, target);
        assert_eq!(view.files.len(), 2);
    }
}

#[tokio::test]
async fn unselected_shared_entry_never_expands() {
    let dir = temp_dir("unselected");
    let cfg = dir.join("config");
    let shared = dir.join("shared");
    let work = dir.join("work");
    for folder in [&cfg, &shared, &work] {
        std::fs::create_dir(folder).unwrap();
    }
    let path = shared.join("active.json");
    let external = path.to_string_lossy().replace('\\', "/");
    let manifest = json!({"active": external, "files":[external]});
    std::fs::write(cfg.join("profiles.json"), manifest.to_string()).unwrap();
    std::fs::write(cfg.join("other.json"), B1).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let mut opts = hub_options(Config::default(), &dir);
    opts.config_dir = Some(cfg.clone());
    opts.server_cwd = Some(work);
    opts.config_loader = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        let mut cfg = Config::default();
        cfg.warnings.push("sentinel-warning".into());
        cfg
    });
    let hub = ref_server::Hub::new(opts);
    let conn = client(&hub);
    let pending = hold_parent(&shared);
    let uncommitted = json!({"$name":"sentinel-label", "model":"p/sentinel-model"});
    std::fs::write(&path, uncommitted.to_string()).unwrap();
    let other = || Request::GetConfigFiles { file: Some("other.json".into()), cwd: None };
    let listed = call(&hub, &conn, other()).await;
    assert!(!listed.to_string().contains("sentinel"));
    let safe = info(listed);
    assert_eq!(safe.raw_text, B1);
    assert_eq!(safe.files.len(), 1);
    assert_eq!(safe.files[0].file, "other.json");
    assert!(safe.warnings.iter().any(|w| w == "Config profile unavailable."));
    assert!(safe.warnings.iter().all(|w| !w.contains(&external)));
    assert!(ref_server::api::handle(&hub, &conn, get_active()).await.is_err());
    std::fs::write(&path, B2).unwrap();
    drop(pending);
    let released = info(call(&hub, &conn, other()).await);
    assert_eq!(released.files.len(), 2);
    assert_eq!(released.files[0].file, external);
    assert_eq!(info(call(&hub, &conn, get_active()).await).raw_text, B2);

    // The override indicator is derived only from a verified row too.
    std::fs::write(cfg.join("profiles.json"), json!({"files":[external]}).to_string()).unwrap();
    let pending = hold_parent(&cfg);
    std::fs::write(cfg.join("ref.jsonc"), uncommitted.to_string()).unwrap();
    let selected = || Request::GetConfigFiles { file: Some(external.clone()), cwd: None };
    let held = call(&hub, &conn, selected()).await;
    assert!(!held.to_string().contains("sentinel"));
    assert!(!info(held).has_jsonc_override);
    std::fs::write(cfg.join("ref.jsonc"), B1).unwrap();
    drop(pending);
    assert!(info(call(&hub, &conn, selected()).await).has_jsonc_override);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn readonly_external_can_unlink() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let srv = start_http_server(Arc::new(|_| MockResp::ok_json(B1.into(), None, None))).await;
    for locked in [true, false] {
        // SAFETY: geteuid has no preconditions. Root can write in 0555.
        if !locked && unsafe { libc::geteuid() } == 0 {
            continue;
        }
        let dir = temp_dir("readonly-unlink");
        let cfg = dir.join("config");
        let parent = dir.join("external");
        let path = parent.join("q.json");
        let file = path.to_string_lossy().into_owned();
        let hub = make_hub_with_cfg_dir(&dir, &cfg);
        let conn = client(&hub);
        let _ = call(&hub, &conn, create_team(&srv.base)).await;
        let initial = info(call(&hub, &conn, create_at(&srv.base, &file)).await);
        let other = team_state(&cfg);
        let state = cfg.join("subscriptions-state.json");
        let rows = || serde_json::from_slice::<Value>(&std::fs::read(&state).unwrap()).unwrap();
        let mut legacy = rows();
        let digest = legacy[&file]["content_sha256"].clone();
        legacy[&file] = json!({"content_sha256":digest, "etag":"legacy"});
        std::fs::write(&state, legacy.to_string()).unwrap();
        let lock = parent.join(".ref-subscriptions.lock");
        if locked {
            std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o400)).unwrap();
        } else {
            std::fs::remove_file(&lock).unwrap();
        }
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
        let before = path.metadata().unwrap();
        let get = || Request::GetConfigFiles { file: Some(file.clone()), cwd: None };
        let migrated = info(call(&hub, &conn, get()).await);
        assert_eq!(migrated.subscription_edits.as_ref().unwrap().status, EditStatus::Ready);
        assert_ne!(revision(&initial), revision(&migrated));
        assert!(rows()[&file]["etag"].is_null());
        assert_eq!(path.metadata().unwrap().modified().unwrap(), before.modified().unwrap());
        let unlink = |rev| Request::SetConfigSubscription {
            file: file.clone(), expected_revision: rev, subscription: None, cwd: None,
        };
        let stale = unlink(Some(revision(&initial)));
        let err = ref_server::api::handle(&hub, &conn, stale).await.unwrap_err();
        assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_STALE));
        std::fs::write(&path, EDIT).unwrap();
        let drift = info(call(&hub, &conn, get()).await);
        assert_eq!(drift.subscription_edits.as_ref().unwrap().status, EditStatus::Drift);
        let prior = std::fs::read(&state).unwrap();
        for rev in [None, Some(revision(&initial)), Some(revision(&migrated))] {
            let err = ref_server::api::handle(&hub, &conn, unlink(rev)).await.unwrap_err();
            assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_STALE));
            assert_eq!(std::fs::read(&state).unwrap(), prior);
        }
        let view = info(call(&hub, &conn, unlink(Some(revision(&drift)))).await);
        assert_eq!(view.selected_file, file);
        assert_eq!(view.raw_text, EDIT);
        assert!(view.subscription_edits.is_none());
        assert!(view.files.iter().any(|f| f.file == file && f.is_external && f.subscription.is_none()));
        assert!(rows().get(file.as_str()).is_none());
        let delete = Request::DeleteConfigFile {
            file: file.clone(), expected_revision: None, cwd: None,
        };
        let removed = info(call(&hub, &conn, delete).await);
        assert!(!removed.files.iter().any(|f| f.file == file));
        assert_eq!(team_state(&cfg), other);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), EDIT);
        let after = path.metadata().unwrap();
        assert_eq!((after.ino(), after.mode()), (before.ino(), before.mode()));
        assert_eq!(parent.metadata().unwrap().mode() & 0o777, 0o555);
        assert_eq!(lock.exists(), locked);
        if locked {
            assert_eq!(lock.metadata().unwrap().mode() & 0o777, 0o400);
        }
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    srv.handle.abort();
}

#[tokio::test]
async fn missing_unlink_returns_active_and_leaf_removal_follows_siblings() {
    let source = Arc::new(Mutex::new(r#"{"retry":{"max_delay":1}}"#));
    let current = source.clone();
    let srv = start_http_server(Arc::new(move |_| {
        MockResp::ok_json(current.lock().unwrap().to_string(), None, None)
    }))
    .await;
    let dir = temp_dir("missing-unlink");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    let initial = info(call(&hub, &conn, create_at(&srv.base, "ref.json")).await);
    let request = save(&initial, r#"{"retry":{}}"#, vec![]);
    let saved = info(call(&hub, &conn, request).await);
    let marks = &saved.subscription_edits.as_ref().unwrap().changes;
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].path, ["retry", "max_delay"]);
    let _ = call(&hub, &conn, create_at(&srv.base, "team.json")).await;
    std::fs::remove_file(cfg.join("team.json")).unwrap();
    let get = Request::GetConfigFiles {
        file: Some("team.json".into()),
        cwd: None,
    };
    let missing = info(call(&hub, &conn, get).await);
    let status = missing.subscription_edits.as_ref().unwrap().status;
    assert_eq!(status, EditStatus::Drift);
    let unlink = Request::SetConfigSubscription {
        file: "team.json".into(),
        subscription: None,
        expected_revision: Some(revision(&missing)),
        cwd: None,
    };
    let view = info(call(&hub, &conn, unlink).await);
    assert_eq!(view.selected_file, "ref.json");
    assert_eq!(view.files.len(), 1);
    assert!(view.files[0].active && view.files[0].subscription.is_some());
    assert_eq!(view.subscription_edits, saved.subscription_edits);
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    *source.lock().unwrap() = r#"{"retry":{"max_delay":3,"respect_headers":true}}"#;
    let refresh = Request::RefreshConfigSubscription {
        file: "ref.json".into(),
        cwd: None,
    };
    let next = info(call(&hub, &conn, refresh).await);
    assert_eq!(next.parsed, json!({"retry":{"respect_headers":true}}));
    assert_eq!(srv.hits.load(Ordering::SeqCst), 3);
    srv.handle.abort();
}

#[tokio::test]
async fn unsafe_effective_never_loaded() {
    use std::fs;
    use std::time::{Duration, Instant};

    // Only the child uses the production loader. No global environment
    // changes, no parent repository discovery, no inherited proxy settings.
    const CASE: &str = "REF_TEST_EXPLICIT_LAYER";
    if let Ok(case) = std::env::var(CASE) {
        #[cfg(target_os = "linux")]
        fn watch_note(path: &std::path::Path) -> (fs::File, i32) {
            use std::os::fd::FromRawFd;
            use std::os::unix::ffi::OsStrExt;
            let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: on success the new descriptor is owned exactly once,
            // and the NUL-terminated pathname outlives inotify_add_watch.
            unsafe {
                let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
                assert!(fd >= 0, "{}", std::io::Error::last_os_error());
                let file = fs::File::from_raw_fd(fd);
                let wd = libc::inotify_add_watch(fd, path.as_ptr(), libc::IN_OPEN | libc::IN_ACCESS);
                assert!(wd >= 0, "{}", std::io::Error::last_os_error());
                (file, wd)
            }
        }

        #[cfg(target_os = "linux")]
        fn check_note(watch: &(fs::File, i32), expect_read: bool) {
            use std::io::{ErrorKind, Read};
            let mut events = &watch.0;
            let mut buffer = [0u8; 4096];
            let mut accessed = false;
            loop {
                let n = match events.read(&mut buffer) {
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    result => result.unwrap(),
                };
                // A watch on a single file has no trailing child name.
                let size = size_of::<libc::inotify_event>();
                assert!(n > 0 && n.is_multiple_of(size));
                for bytes in buffer[..n].chunks_exact(size) {
                    // SAFETY: one complete header, not necessarily aligned.
                    let event = unsafe { bytes.as_ptr().cast::<libc::inotify_event>().read_unaligned() };
                    assert_eq!(event.len, 0);
                    assert_eq!(event.wd, watch.1);
                    assert!(matches!(event.mask, libc::IN_OPEN | libc::IN_ACCESS));
                    assert!(expect_read, "unexpected access to expansion target");
                    accessed |= event.mask == libc::IN_ACCESS;
                }
            }
            assert_eq!(accessed, expect_read);
        }

        let home = std::env::current_dir().unwrap();
        let scratch = dunce::canonicalize(env!("CARGO_TARGET_TMPDIR")).unwrap();
        assert!(dunce::canonicalize(&home).unwrap().starts_with(scratch));
        assert!(home.file_name().unwrap().to_string_lossy().starts_with("ref-test-explicit-"));
        fs::create_dir(home.join(".git")).unwrap();
        fs::write(home.join("clean.json"), "{}").unwrap();
        let work = home.join("work");
        fs::create_dir(&work).unwrap();
        let plain = work.join("override");
        let contents = if case == "plain-repeat" {
            r#"{"model":"p/b","permission":{"bash":"deny"}}"#
        } else {
            r#"{"model":"p/b"}"#
        };
        fs::write(&plain, contents).unwrap();
        fs::write(work.join("first"), r#"{"model":"p/c","small_model":"p/c"}"#).unwrap();
        if case == "reserved" {
            fs::write(work.join(".ref-subscriptions.fixture"), r#"{"model":"p/b"}"#).unwrap();
        }
        let cfg = home.join("xdg/ref");
        let path = cfg.join("ref.jsonc");
        let srv = start_http_server(Arc::new(|_| {
            MockResp::ok_json(r#"{"model":"p/b"}"#.into(), None, None)
        })).await;
        let mut opts = ref_server::HubOptions::new(home.join("data"));
        opts.config_dir = Some(cfg.clone());
        opts.home = Some(home.clone());
        opts.server_cwd = Some(home.clone());
        let hub = ref_server::Hub::new(opts);
        let conn = client(&hub);
        let team = json!({
            "proxy":"direct", "update":{"check":"off"}, "model":"p/a",
            "mcp":{"idle":{"command":["unused"],"enabled":false}},
            "provider":{"p":{"api":"chat", "models":{"a":{},"b":{},"c":{}}}}
        });
        let save_team = Request::SaveConfigFile {
            file: TEAM.into(), content: team.to_string(), expected_revision: None,
            release_ids: vec![], cwd: None,
        };
        let _ = call(&hub, &conn, save_team).await;
        let select = Request::SelectConfigFile { file: TEAM.into(), cwd: None };
        let _ = call(&hub, &conn, select).await;
        // A reserved explicit name cannot have a successful checked load.
        // Only this negative control needs its old session before binding.
        let early = if case == "reserved" {
            Some(session(&hub, &home, "existing", BUILD).await)
        } else {
            None
        };
        let created = info(call(&hub, &conn, create_at(&srv.base, "ref.jsonc")).await);
        assert_eq!(created.subscription_edits.unwrap().status, EditStatus::Ready);
        let mut manifest = ref_config::load_profiles_manifest(&cfg).unwrap().unwrap();
        assert_eq!(manifest.active.as_deref(), Some(TEAM));
        assert_eq!(manifest.subscriptions.len(), 1);
        assert_eq!(manifest.subscriptions[0].file, "ref.jsonc");
        let covered = matches!(
            case.as_str(),
            "absolute" | "relative" | "both" | "home" | "managed-first" | "managed-last"
        );
        let model = match case.as_str() {
            "control" => "p/a",
            "managed-first" => "p/c",
            _ => "p/b",
        };
        let live = match early {
            Some(live) => live,
            None => session(&hub, &home, "existing", BUILD).await,
        };
        assert_eq!(live.info().model.key(), model, "clean override: {case}");
        let prior = live.lock().cfg.clone();
        assert_eq!(prior.model.as_ref().unwrap().key(), model);
        if case == "plain-both" {
            // OPENCODE_CONFIG contributed a separate key; REF_CONFIG won model.
            assert_eq!(prior.small_model.as_ref().unwrap().key(), "p/c");
        } else if case == "plain-repeat" {
            // Unlike the model, permission rules accumulate per document.
            assert_ne!(prior.permission, perms(json!({})));
            assert_ne!(prior.permission, perms(json!({"bash":"deny"})));
        }
        let mcp = hub.mcp.status(&prior);
        assert_eq!(mcp.len(), 1);
        assert_eq!(mcp[0].status, ref_proto::MCP_DISABLED);
        let _ = conn.out.drain();
        let note = cfg.join("fixture-note");
        fs::write(&note, "sentinel-expansion").unwrap();
        let substitute = r#"{"model":"p/a","note":"{file:fixture-note}"}"#;
        #[cfg(target_os = "linux")]
        let watch = {
            let watch = watch_note(&note);
            // Explicit-only calibration with the same relative expansion and
            // base directory. Neither discovery nor the binding supplies it.
            let cwd = home.join("calibration");
            fs::create_dir(&cwd).unwrap();
            let layer = cfg.join("calibration");
            fs::write(&layer, substitute).unwrap();
            let _ = ref_config::load_in(None, &[], Some(&cwd), &cwd, &|key| {
                (key == "REF_CONFIG").then(|| layer.to_str().unwrap().to_owned())
            });
            check_note(&watch, true);
            fs::remove_file(layer).unwrap();
            watch
        };
        let denied = async || {
            for request in [
                Request::GetConfig { cwd: None },
                Request::ReloadConfig { cwd: None },
                Request::McpStatus { cwd: None },
                create_at(&srv.base, "new.json"),
            ] {
                let err = ref_server::api::handle(&hub, &conn, request).await.unwrap_err();
                #[cfg(target_os = "linux")]
                check_note(&watch, false);
                assert!(!err.message.contains("sentinel") && !err.message.contains("fixture-note"));
                assert!(Arc::ptr_eq(&prior, &live.lock().cfg));
                assert_eq!(live.info().model.key(), model);
                assert_eq!(hub.mcp.status(&prior), mcp);
                let frames = conn.out.drain();
                assert!(!frames.iter().any(|f| matches!(f, ServerFrame::ConfigChanged { .. })));
                assert!(!cfg.join("new.json").exists());
                assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
            }
        };

        if case == "reserved" {
            denied().await;
        } else if case.starts_with("plain-") {
            let get = Request::GetConfigFiles {
                file: Some(plain.to_str().unwrap().into()), cwd: None,
            };
            assert!(ref_server::api::handle(&hub, &conn, get).await.is_err());
            if case == "plain-absolute" {
                // Each fault starts from the same successful ordinary layer.
                let saved = work.join("saved");
                fs::rename(&plain, &saved).unwrap();
                denied().await;
                for source in [&path, &cfg.join("subscriptions-state.json")] {
                    fs::hard_link(source, &plain).unwrap();
                    denied().await;
                    fs::remove_file(&plain).unwrap();
                }
                #[cfg(unix)]
                {
                    std::os::unix::fs::symlink(&path, &plain).unwrap();
                    denied().await;
                    fs::remove_file(&plain).unwrap();
                }
                fs::rename(saved, &plain).unwrap();
                #[cfg(unix)]
                {
                    let actual = home.join("actual");
                    fs::rename(&work, &actual).unwrap();
                    std::os::unix::fs::symlink(&actual, &work).unwrap();
                    denied().await;
                    fs::remove_file(&work).unwrap();
                    fs::rename(actual, &work).unwrap();
                }
                let held = hold_parent(&work);
                denied().await;
                drop(held);
                fs::remove_file(work.join(".ref-subscriptions.lock")).unwrap();
                let profiles = cfg.join("profiles.json");
                let original = fs::read(&profiles).unwrap();
                let mut alias = manifest.subscriptions[0].clone();
                alias.file = path.to_str().unwrap().replace('\\', "/");
                manifest.subscriptions.push(alias);
                fs::write(&profiles, serde_json::to_vec(&manifest).unwrap()).unwrap();
                denied().await;
                fs::write(profiles, original).unwrap();
            }
            // Drift of an idle subscription must not suppress an unrelated
            // explicit override or expose the idle expansion to the loader.
            fs::write(&path, substitute).unwrap();
            let _ = call(&hub, &conn, Request::ReloadConfig { cwd: None }).await;
            let frames = conn.out.drain();
            assert!(frames.iter().any(|f| matches!(f, ServerFrame::ConfigChanged { .. })));
            let status = call(&hub, &conn, Request::McpStatus { cwd: None }).await;
            assert_eq!(status["servers"], json!(mcp));
            assert_eq!(live.lock().cfg.model.as_ref().unwrap().key(), model);
            assert_eq!(live.info().model.key(), model);
            assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
            #[cfg(target_os = "linux")]
            check_note(&watch, false);
        } else {
            for replacement in [Some(substitute), Some("{"), None] {
                match replacement {
                    Some(bytes) => fs::write(&path, bytes).unwrap(),
                    None => fs::remove_file(&path).unwrap(),
                }
                if covered {
                    denied().await;
                } else {
                    assert_eq!(case, "control");
                    let _ = call(&hub, &conn, Request::ReloadConfig { cwd: None }).await;
                    #[cfg(target_os = "linux")]
                    check_note(&watch, false);
                }
                assert_eq!(live.info().model.key(), model);
                assert_eq!(srv.hits.load(Ordering::SeqCst), 1);
            }
        }
        srv.handle.abort();
        fs::write(home.join("completed"), case).unwrap();
        return;
    }
    #[cfg(not(target_os = "linux"))]
    eprintln!("T3 expansion access unverified: no inotify on this platform");
    for case in [
        "control", "absolute", "relative", "both", "home",
        "plain-absolute", "plain-relative", "plain-both", "plain-home", "plain-repeat",
        "managed-first", "managed-last", "reserved",
    ] {
        // Windows home discovery uses the user profile API, not HOME.
        if cfg!(windows) && matches!(case, "home" | "plain-home") {
            continue;
        }
        let home = dunce::canonicalize(temp_dir("explicit")).unwrap();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "unsafe_effective_never_loaded"])
            .current_dir(&home).env_clear()
            .env(CASE, case).env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("xdg"));
        #[cfg(windows)]
        if let Some(system) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", system);
        }
        let bound = "xdg/ref/ref.jsonc";
        let plain = "work/override";
        match case {
            "control" => {}
            "absolute" => { cmd.env("REF_CONFIG", home.join(bound)); }
            "relative" => { cmd.env("OPENCODE_CONFIG", bound); }
            "both" => { cmd.env("OPENCODE_CONFIG", "clean.json").env("REF_CONFIG", bound); }
            "home" => { cmd.env("REF_CONFIG", "~/xdg/ref/ref.jsonc"); }
            "plain-absolute" => { cmd.env("REF_CONFIG", home.join(plain)); }
            "plain-relative" => { cmd.env("OPENCODE_CONFIG", plain); }
            "plain-both" => { cmd.env("OPENCODE_CONFIG", "work/first").env("REF_CONFIG", plain); }
            "plain-home" => { cmd.env("REF_CONFIG", "~/work/override"); }
            "plain-repeat" => { cmd.env("OPENCODE_CONFIG", plain).env("REF_CONFIG", plain); }
            "managed-first" => { cmd.env("OPENCODE_CONFIG", bound).env("REF_CONFIG", "work/first"); }
            "managed-last" => { cmd.env("OPENCODE_CONFIG", "work/first").env("REF_CONFIG", bound); }
            "reserved" => { cmd.env("REF_CONFIG", "work/.ref-subscriptions.fixture"); }
            _ => unreachable!(),
        }
        let mut child = cmd.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "{case}");
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                child.wait().unwrap();
                panic!("explicit layer child timed out: {case}");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(fs::read_to_string(home.join("completed")).unwrap(), case);
        if case.starts_with("plain-") || case == "reserved" {
            assert!(home.join(bound).is_file());
        } else {
            let err = home.join(bound).symlink_metadata().unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        }
        assert!(home.join("xdg/ref/profiles.json").exists());
    }

    let srv = start_http_server(Arc::new(|_| {
        let raw = json!({
            "proxy":"direct", "update":{"check":"off"}, "model":"p/a",
            "provider":{"p":{"api":"chat","models":{"a":{}}}}
        });
        MockResp::ok_json(raw.to_string(), None, None)
    }))
    .await;
    let dir = temp_dir("unsafe-effective");
    let cfg = dir.join("config");
    let work = dir.join("work");
    let setup = make_hub_with_cfg_dir(&dir, &cfg);
    let loader = setup.opts.config_loader.clone();
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = reads.clone();
    let mut opts = hub_options(Config::default(), &dir.join("counted"));
    opts.config_dir = Some(cfg.clone());
    opts.server_cwd = Some(work.clone());
    opts.config_loader = Arc::new(move |cwd| {
        counted.fetch_add(1, Ordering::SeqCst);
        loader(cwd)
    });
    let hub = ref_server::Hub::new(opts);
    let conn = client(&hub);
    let _ = call(&hub, &conn, create_team(&srv.base)).await;
    let _ = call(&hub, &conn, create_at(&srv.base, "ref.jsonc")).await;
    let live = session(&hub, &work, "existing", BUILD).await;
    assert_eq!(live.info().model.key(), "p/a");
    let _ = conn.out.drain();
    let path = cfg.join("ref.jsonc");
    let before = reads.load(Ordering::SeqCst);
    for replacement in [Some("{"), Some(r#"{"model":"p/b"}"#), None] {
        match replacement {
            Some(raw) => std::fs::write(&path, raw).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        let _ = call(&hub, &conn, get_team()).await;
        for req in [
            Request::GetConfig { cwd: None },
            Request::ReloadConfig { cwd: None },
            refresh(),
            create_at(&srv.base, "new.json"),
        ] {
            assert!(ref_server::api::handle(&hub, &conn, req).await.is_err());
        }
        assert_eq!(live.info().model.key(), "p/a");
        assert_eq!(reads.load(Ordering::SeqCst), before);
        assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(cfg.join(TEAM), &path).unwrap();
        let _ = call(&hub, &conn, get_team()).await;
        let req = Request::ReloadConfig { cwd: None };
        assert!(ref_server::api::handle(&hub, &conn, req).await.is_err());
        assert_eq!(reads.load(Ordering::SeqCst), before);
        assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
        std::fs::remove_file(&path).unwrap();
    }
    let frames = conn.out.drain();
    assert!(!frames.iter().any(|f| matches!(f, ServerFrame::ConfigChanged { .. })));

    // With explicit active, the missing second default is no longer a layer.
    let select = Request::SelectConfigFile {
        file: TEAM.into(),
        cwd: None,
    };
    let _ = call(&hub, &conn, select).await;
    let _ = call(&hub, &conn, Request::ReloadConfig { cwd: None }).await;
    assert_eq!(srv.hits.load(Ordering::SeqCst), 3);
    let _ = conn.out.drain();
    let before = reads.load(Ordering::SeqCst);
    std::fs::write(cfg.join(TEAM), B2).unwrap();
    let drift = info(call(&hub, &conn, get_active()).await);
    assert_eq!(drift.subscription_edits.unwrap().status, EditStatus::Drift);
    let req = Request::ReloadConfig { cwd: None };
    assert!(ref_server::api::handle(&hub, &conn, req).await.is_err());
    assert_eq!(live.info().model.key(), "p/a");
    assert_eq!(reads.load(Ordering::SeqCst), before);
    assert_eq!(srv.hits.load(Ordering::SeqCst), 3);
    let frames = conn.out.drain();
    assert!(!frames.iter().any(|f| matches!(f, ServerFrame::ConfigChanged { .. })));
    srv.handle.abort();
}

#[tokio::test]
async fn trust_and_permission_replay() {
    let body = Arc::new(Mutex::new(r#"{"tools":{"bash":true}}"#));
    let current = body.clone();
    let srv = start_http_server(Arc::new(move |_| {
        MockResp::ok_json(current.lock().unwrap().to_string(), Some("\"v1\""), None)
    }))
    .await;
    let dir = temp_dir("subscription-permission");
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    let initial = info(call(&hub, &conn, create_team(&srv.base)).await);
    let select = Request::SelectConfigFile {
        file: TEAM.into(),
        cwd: None,
    };
    let _ = call(&hub, &conn, select).await;
    let req = save(&initial, r#"{"tools":{"bash":false}}"#, vec![]);
    let pinned = info(call(&hub, &conn, req).await);
    let previous = team_state(&cfg);
    let mut revision_before = revision(&pinned);
    for (candidate, expected, code) in [
        (
            r#"{"tools":{"bash":true},"permission":{"shell":"allow"}}"#,
            EditStatus::Conflict,
            ref_proto::ERR_CONFIG_CONFLICT,
        ),
        (
            r#"{"tools":{"bash":true},"instructions":["sentinel.txt"]}"#,
            EditStatus::TrustRequired,
            ref_proto::ERR_CONFIG_TRUST_REQUIRED,
        ),
    ] {
        *body.lock().unwrap() = candidate;
        let err = ref_server::api::handle(&hub, &conn, refresh()).await.unwrap_err();
        assert_eq!(err.code, Some(code));
        assert!(!err.message.contains("sentinel"));
        let view = info(call(&hub, &conn, get_team()).await);
        assert_eq!(view.raw_text, pinned.raw_text);
        assert_ne!(revision(&view), revision_before);
        revision_before = revision(&view);
        assert_eq!(view.subscription_edits.as_ref().unwrap().status, expected);
        let state = team_state(&cfg);
        assert_preserved(&previous, &state);
        assert_eq!(state["record"]["candidate"]["raw"], candidate);
        let work = dir.join("work");
        let loaded = ref_config::load_in(
            None,
            std::slice::from_ref(&cfg),
            Some(&work),
            &work,
            &|_| None,
        );
        assert_eq!(
            loaded.permission_for(BUILD, "bash", "fixture"),
            ref_config::Action::Deny
        );
        if expected == EditStatus::TrustRequired {
            let before = disk(&cfg);
            let err = ref_server::api::handle(&hub, &conn, reset_all(&view)).await.unwrap_err();
            assert_eq!(err.code, Some(code));
            assert!(before == disk(&cfg));
        }
    }
    assert_eq!(srv.hits.load(Ordering::SeqCst), 3);
    let requests = srv.recorded.lock().unwrap();
    assert!(requests[1].headers.contains_key("if-none-match"));
    assert!(!requests[2].headers.contains_key("if-none-match"));
    srv.handle.abort();
}
