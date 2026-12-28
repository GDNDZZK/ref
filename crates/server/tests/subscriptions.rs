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
use ref_server::Hub;
use ref_server::session::Session;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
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
    serde_json::from_value(result).unwrap_or_else(|_| panic!("invalid config response"))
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
    let state: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("invalid subscription state"));
    state[TEAM].clone()
}

fn assert_preserved(old: &Value, current: &Value) {
    for field in ["etag", "last_modified", "last_updated_at", "content_sha256"] {
        assert!(old[field] == current[field], "changed accepted metadata: {field}");
    }
    for field in ["binding", "base", "patch", "effective_sha256"] {
        assert!(old["record"][field] == current["record"][field], "changed record: {field}");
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

const OLD_TAG: &str = "\"accepted\"";
const NEW_TAG: &str = "\"pending\"";
const OLD_DATE: &str = "Wed, 01 Jan 2025 00:00:00 GMT";
const NEW_DATE: &str = "Thu, 02 Jan 2025 00:00:00 GMT";
const MARKER: &str = "SYNTHETIC-merge-recipient-72e9";
const COMPAT_LAYER: &str = r#"{"agent":{"build":{"model":"q/m"}}}"#;

// Use the same one-field edit on B and N. Only the former goes through Save;
// the latter is a counterfactual control, never installed in the subscription.
struct MergeSample {
    tag: &'static str,
    base: Value,
    draft: Value,
    next: Value,
    hypothetical: Value,
    path: &'static [&'static str],
}

impl MergeSample {
    fn new(
        tag: &'static str,
        base: Value,
        next: Value,
        path: &'static [&'static str],
        edit: impl Fn(&mut Value),
    ) -> Self {
        let mut draft = base.clone();
        let mut hypothetical = next.clone();
        edit(&mut draft);
        edit(&mut hypothetical);
        Self { tag, base, draft, next, hypothetical, path }
    }
}

fn load_sample(cfg: &std::path::Path, work: &std::path::Path) -> Config {
    ref_config::load_in(None, &[cfg.to_owned()], Some(work), work, &|key| {
        (key == "REF_TEST_SYNTHETIC_72E9").then(|| MARKER.to_owned())
    })
}

fn control_profile(cfg: &std::path::Path, effective: &Value) {
    std::fs::create_dir_all(cfg.join("profiles")).unwrap();
    std::fs::write(cfg.join("profiles.json"), json!({"active":TEAM}).to_string()).unwrap();
    std::fs::write(cfg.join(TEAM), effective.to_string()).unwrap();
}

fn assert_private(message: &str) {
    for hidden in [
        "SYNTHETIC", "private-key", "private-path", "127.0.0.1", "://", "/", "\\",
        "creatable", "spawn", "permission", "delay", "prompt", "description", "note",
        "instructions", "hidden", "body", "model", "variant", "agent", "disable",
        "provider", "baseURL", "team.json",
    ] {
        assert!(!message.contains(hidden), "configuration error exposed private data");
    }
}

async fn rejected(
    hub: &Arc<ref_server::Hub>,
    conn: &Arc<ref_server::hub::Conn>,
    request: Request,
    code: &str,
    tag: &str,
) {
    let Err(err) = ref_server::api::handle(hub, conn, request).await else {
        panic!("{tag}: accepted a request that should fail with {code}");
    };
    assert_eq!(err.code, Some(code), "{tag}");
    assert_private(&err.message);
}

fn no_config_change(conn: &ref_server::hub::Conn) {
    assert!(!conn.out.drain().iter().any(|f| matches!(f, ServerFrame::ConfigChanged { .. })));
}

fn items(ids: Vec<String>) -> ResetTarget {
    ResetTarget::Items { ids, draft_paths: vec![] }
}

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn compat_for(tag: &str) -> Option<&'static str> {
    match tag {
        "R2" => Some(COMPAT_LAYER),
        "a3_alias" => Some(r#"{"mode":{"plan":{"disable":false}}}"#),
        "a4_alias" => Some(r#"{"mode":{"a":{"disable":false}}}"#),
        "a4_lower" => Some(r#"{"mode":{"a":{"delay":{"bash":0}}}}"#),
        "spawn_mask" => Some(r#"{"agent":{"a":{"can_spawn":null}}}"#),
        "fallback_lower" | "fallback_hide" | "fallback_child" => {
            Some(r#"{"default_agent":"compaction"}"#)
        }
        "alias_provider" => Some(r#"{"mode":{"build":{"disable":false}}}"#),
        "alias_variant" => Some(
            r#"{"mode":{"build":{"disable":false}},"agent":{"build":{"variant":"v"}}}"#,
        ),
        "lower_top" => Some(r#"{"mode":{"build":{"disable":true}}}"#),
        "default_mask" => Some(r#"{"agent":{"a":{"model":"q/m"}}}"#),
        "variant_wire" => Some(r#"{"agent":{"build":{"variant":"v"}}}"#),
        _ => None,
    }
}

fn check_compat(cfg: &std::path::Path, compat: Option<&str>) {
    let path = cfg.join("opencode.json");
    match compat {
        Some(text) => assert!(std::fs::read(path).unwrap() == text.as_bytes()),
        None => assert!(!path.try_exists().unwrap()),
    }
}

fn assert_refresh_fetch(srv: &MockHttpServer, attempt: usize, tag: &str) {
    assert_eq!(srv.hits.load(Ordering::SeqCst), attempt + 1, "{tag}: refresh count");
    let request = srv.recorded.lock().unwrap()[attempt].clone();
    assert!(request.path == "/private-path", "{tag}: wrong source");
    let header = |key: &str| request.headers.get(key).map(String::as_str);
    assert!(
        header("if-none-match") == (attempt == 1).then_some(OLD_TAG),
        "{tag}: entity header"
    );
    assert!(
        header("if-modified-since") == (attempt == 1).then_some(OLD_DATE),
        "{tag}: date header"
    );
}

// An Ok response alone (e.g. a no-op) is not evidence of the unsafe publication.
fn assert_published(sample: &MergeSample, cfg: &Path, old: &Value, srv: &MockHttpServer) {
    let tag = sample.tag;
    assert_refresh_fetch(srv, 1, tag);
    let state = team_state(cfg);
    let record = &state["record"];
    let next = sample.next.to_string();
    assert!(
        record["base"] == next && record["base"] != old["record"]["base"],
        "{tag}: new base not published"
    );
    assert!(record["patch"] == old["record"]["patch"], "{tag}: changed saved operation");
    assert!(record["binding"] == old["record"]["binding"], "{tag}: changed binding");
    assert!(record["candidate"].is_null(), "{tag}: retained candidate");
    assert!(record["blocked"] == json!([]), "{tag}: published blockers");
    assert!(record["trust_required"] == json!(false), "{tag}: published trust bit");
    assert!(state["content_sha256"] == digest(next.as_bytes()), "{tag}: wrong base digest");
    assert!(
        state["etag"] == NEW_TAG && state["last_modified"] == NEW_DATE,
        "{tag}: wrong published validators"
    );
    let bytes = std::fs::read(cfg.join(TEAM)).unwrap();
    let Ok(published) = serde_json::from_slice::<Value>(&bytes) else {
        panic!("{tag}: invalid published document");
    };
    assert!(
        published == sample.hypothetical && published != sample.draft,
        "{tag}: effective edit not published"
    );
    assert!(record["effective_sha256"] == digest(&bytes), "{tag}: wrong published digest");
    check_compat(cfg, compat_for(tag));
}

async fn check_candidate(
    sample: &MergeSample,
    hub: &Arc<ref_server::Hub>,
    cfg: &std::path::Path,
    expected: EditStatus,
    observe_held: impl std::future::Future<Output = ()>,
) {
    check_candidate_with(sample, hub, cfg, expected, async {}, observe_held).await;
}

async fn check_candidate_with(
    sample: &MergeSample,
    hub: &Arc<ref_server::Hub>,
    cfg: &std::path::Path,
    expected: EditStatus,
    before_refresh: impl std::future::Future<Output = ()>,
    observe_held: impl std::future::Future<Output = ()>,
) {
    use ref_proto::{ERR_CONFIG_CONFLICT, ERR_CONFIG_STALE, ERR_CONFIG_TRUST_REQUIRED};

    let tag = sample.tag;
    let trust = expected == EditStatus::TrustRequired;
    let code = if trust { ERR_CONFIG_TRUST_REQUIRED } else { ERR_CONFIG_CONFLICT };
    let next = sample.next.to_string();
    let reply = Arc::new(Mutex::new(MockResp::ok_json(
        sample.base.to_string(), Some(OLD_TAG), Some(OLD_DATE),
    )));
    let source = reply.clone();
    let srv = start_http_server(Arc::new(move |_| source.lock().unwrap().clone())).await;
    let conn = client(hub);
    let success = |req| ref_server::api::handle(hub, &conn, req);
    let initial = info(
        success(create_team(&srv.base))
            .await
            .unwrap_or_else(|_| panic!("{tag}: initial bind failed")),
    );
    assert!(initial.subscription_edits.as_ref().unwrap().changes.is_empty());
    let compat = compat_for(tag);
    if let Some(text) = compat {
        // Let the store create the private directory first. Keep the same
        // lower layer from before activation through both refreshes and Save.
        std::fs::write(cfg.join("opencode.json"), text).unwrap();
    }
    let select = Request::SelectConfigFile { file: TEAM.into(), cwd: None };
    let _ = success(select).await.unwrap_or_else(|_| panic!("{tag}: selection failed"));
    let req = save(&initial, &sample.draft.to_string(), vec![]);
    let saved = info(success(req).await.unwrap_or_else(|_| panic!("{tag}: initial save failed")));
    assert!(saved.files.iter().any(|f| f.file == TEAM && f.active));
    assert!(saved.parsed == sample.draft, "{tag}: wrong initial edit");
    let edits = saved.subscription_edits.as_ref().unwrap();
    assert_eq!(edits.status, EditStatus::Ready);
    assert_eq!(edits.changes.len(), 1, "{tag}");
    let id = edits.changes[0].id.clone().unwrap();
    assert!(!id.is_empty() && !edits.changes[0].blocked);
    let ids = vec![id.clone()];
    let old = team_state(cfg);
    let effective = std::fs::read(cfg.join(TEAM)).unwrap();
    assert!(effective == saved.raw_text.as_bytes());
    assert!(old["etag"] == OLD_TAG && old["last_modified"] == OLD_DATE, "{tag}: old validators");
    assert!(old["last_updated_at"].is_i64());
    assert!(initial.parsed == sample.base && old["record"]["base"] == initial.raw_text);
    assert!(old["record"]["candidate"].is_null(), "{tag}: unexpected initial candidate");
    assert!(old["record"]["binding"].is_string(), "{tag}: missing initial binding");
    assert_eq!(old["record"]["patch"].as_array().unwrap().len(), 1);
    assert!(old["content_sha256"] == digest(initial.raw_text.as_bytes()), "{tag}: base digest");
    assert!(old["record"]["effective_sha256"] == digest(&effective), "{tag}: saved digest");
    let op = &old["record"]["patch"][0];
    assert!(op["id"] == id, "{tag}: saved operation ID");
    assert!(op["path"] == json!(sample.path), "{tag}: saved operation path");
    if tag == "A2" {
        assert!(op["action"] == "Remove", "{tag}: saved removal");
        assert!(edits.changes[0].path.is_empty()); // redacted tombstone
    } else {
        assert!(op["action"]["Put"].is_string());
        // Project the persisted value, not just the intended edit, onto N in memory.
        let mut replay = sample.next.clone();
        let mut target = &mut replay;
        for &key in sample.path {
            target = &mut target[key];
        }
        *target = serde_json::from_str(op["action"]["Put"].as_str().unwrap())
            .unwrap_or_else(|_| panic!("{tag}: invalid saved value"));
        assert!(replay == sample.hypothetical, "{tag}: counterfactual differs from saved Put");
    }

    check_compat(cfg, compat);
    before_refresh.await;
    assert_eq!(srv.hits.load(Ordering::SeqCst), 1, "{tag}: traffic before refresh");
    let observer = client(hub);
    let _ = conn.out.drain();
    *reply.lock().unwrap() = MockResp::ok_json(next.clone(), Some(NEW_TAG), Some(NEW_DATE));
    let m4 = matches!(
        tag,
        "a3_alias" | "a4_alias" | "a4_lower" | "spawn_mask" | "fallback_lower"
            | "fallback_hide" | "reload_child" | "reload_disabled" | "default_mask" | "variant_wire"
    );
    let gr = matches!(
        tag,
        "alias_provider" | "alias_variant" | "lower_top" | "fallback_child"
            | "reload_variant" | "reload_parent"
    );
    let mut first_revision = None;
    for attempt in 1..=2 {
        if (m4 || gr) && attempt == 1 {
            let Err(err) = ref_server::api::handle(hub, &conn, refresh()).await else {
                assert_published(sample, cfg, &old, &srv);
                if gr {
                    panic!("GR_FIRST_REFRESH_ACCEPTED: {tag}");
                }
                panic!("M4_FIRST_REFRESH_ACCEPTED: {tag}");
            };
            assert_eq!(err.code, Some(code), "{tag}");
            assert_private(&err.message);
        } else {
            rejected(hub, &conn, refresh(), code, tag).await;
        }
        assert_refresh_fetch(&srv, attempt, tag);
        let held = info(success(get_team()).await.unwrap_or_else(|_| panic!("{tag}: get failed")));
        let edits = held.subscription_edits.as_ref().unwrap();
        assert!(revision(&held) != revision(&saved), "{tag}: unchanged revision");
        if attempt == 1 {
            first_revision = Some(edits.revision.clone());
        } else {
            assert!(
                first_revision.as_ref() == Some(&edits.revision),
                "{tag}: duplicate candidate changed revision"
            );
        }
        assert_eq!(edits.status, expected, "{tag}");
        assert_eq!(edits.changes.len(), 1);
        assert!(edits.changes[0].id.as_ref() == Some(&id), "{tag}: changed ID");
        assert_eq!(edits.changes[0].blocked, !trust);
        let team = held.files.iter().find(|f| f.file == TEAM).unwrap();
        assert!(team.active, "{tag}: subscription no longer active");
        let sub = team.subscription.as_ref().unwrap();
        assert_private(sub.last_error.as_deref().unwrap());
        assert!(held.raw_text.as_bytes() == effective);
        assert!(held.parsed == sample.draft, "{tag}: changed effective edit");
        assert!(std::fs::read(cfg.join(TEAM)).unwrap() == effective);
        check_compat(cfg, compat);
        let state = team_state(cfg);
        // Fail without dumping either document or the prompt-bearing patch.
        assert!(state["record"]["base"] == initial.raw_text);
        assert!(state["record"]["patch"] == old["record"]["patch"]);
        assert_preserved(&old, &state);
        assert_private(state["last_error"].as_str().unwrap());
        let record = &state["record"];
        assert!(record["trust_required"] == trust, "{tag}: wrong trust bit");
        let blocked = if trust { json!([]) } else { json!(ids) };
        assert!(record["blocked"] == blocked, "{tag}: wrong blockers");
        let candidate = &record["candidate"];
        assert!(candidate["raw"] == next);
        assert!(candidate["sha256"] == digest(next.as_bytes()), "{tag}: candidate digest");
        assert!(candidate["etag"] == NEW_TAG, "{tag}: candidate entity validator");
        assert!(candidate["last_modified"] == NEW_DATE, "{tag}: candidate date validator");
        no_config_change(&conn);
        no_config_change(&observer);
    }

    let held = info(success(get_team()).await.unwrap_or_else(|_| panic!("{tag}: get failed")));
    let before = disk(cfg);
    let compat_mtime = || {
        compat.map(|_| cfg.join("opencode.json").metadata().unwrap().modified().unwrap())
    };
    let lower_before = compat_mtime();
    for req in [reset_all(&saved), save(&saved, &next, ids.clone())] {
        rejected(hub, &conn, req, ERR_CONFIG_STALE, tag).await;
    }
    for req in [save(&held, &held.raw_text, vec![]), save(&held, &next, vec![])] {
        rejected(hub, &conn, req, code, tag).await;
    }
    let target = preview(&held, &held.raw_text, vec![], items(ids.clone()));
    let resolution = if trust {
        if gr {
            let manual = sample.hypothetical.to_string();
            for req in [
                preview(&held, &manual, vec![], items(ids.clone())),
                preview(&held, &manual, ids.clone(), ResetTarget::All),
                save(&held, &manual, vec![]),
                save(&held, &manual, ids.clone()),
            ] {
                rejected(hub, &conn, req, code, tag).await;
            }
        }
        for req in [
            reset_all(&held),
            target,
            preview(&held, &next, ids.clone(), ResetTarget::All),
            save(&held, &held.raw_text, ids.clone()),
            save(&held, &next, ids),
        ] {
            rejected(hub, &conn, req, code, tag).await;
        }
        None
    } else {
        // An unrelated, valid draft reset cannot clear the saved blocker.
        let mut draft = sample.draft.clone();
        draft["private-key"] = json!(MARKER);
        let unrelated = ResetTarget::Items {
            ids: vec![],
            draft_paths: vec![vec!["private-key".into()]],
        };
        let req = preview(&held, &draft.to_string(), vec![], unrelated);
        rejected(hub, &conn, req, code, tag).await;
        let exact: ConfigResetPreview =
            serde_json::from_value(call(hub, &conn, target).await).unwrap();
        let all: ConfigResetPreview =
            serde_json::from_value(call(hub, &conn, reset_all(&held)).await).unwrap();
        for result in [&exact, &all] {
            assert!(result.file == TEAM, "{tag}: preview file");
            assert!(result.revision == revision(&held), "{tag}: preview revision");
            assert!(result.raw_text == next);
            assert!(result.release_ids == ids, "{tag}: preview release IDs");
            assert!(result.changes.is_empty());
        }
        // A successful preview supplies no authority for a different draft.
        let mut changed = sample.next.clone();
        changed["proxy"] = json!("direct");
        let req = save(&held, &changed.to_string(), exact.release_ids.clone());
        rejected(hub, &conn, req, ERR_CONFIG_TRUST_REQUIRED, tag).await;
        Some(exact)
    };
    assert!(before == disk(cfg));
    assert!(lower_before == compat_mtime(), "{tag}: lower layer rewritten");
    check_compat(cfg, compat);
    assert_eq!(srv.hits.load(Ordering::SeqCst), 3);
    no_config_change(&conn);
    no_config_change(&observer);
    observe_held.await;
    if let Some(reset) = resolution {
        let req = save(&held, &reset.raw_text, reset.release_ids);
        let accepted = info(call(hub, &conn, req).await);
        assert!(revision(&accepted) != revision(&held), "{tag}: unchanged reset revision");
        let edits = accepted.subscription_edits.unwrap();
        assert_eq!(edits.status, EditStatus::Ready);
        assert!(edits.changes.is_empty());
        let state = team_state(cfg);
        assert!(
            state["etag"] == NEW_TAG && state["last_modified"] == NEW_DATE,
            "{tag}: reset validators"
        );
        assert!(state["content_sha256"] == digest(next.as_bytes()), "{tag}: reset digest");
        assert!(
            state["record"]["effective_sha256"] == state["content_sha256"],
            "{tag}: effective digest"
        );
        assert!(state["record"]["binding"] == old["record"]["binding"], "{tag}: reset binding");
        assert!(state["record"]["trust_required"] == json!(false), "{tag}: reset trust bit");
        assert!(state["record"]["base"] == next);
        assert!(state["record"]["candidate"].is_null());
        assert!(state["record"]["patch"] == json!([]), "{tag}: reset patch");
        assert!(state["record"]["blocked"] == json!([]), "{tag}: reset blockers");
        assert!(std::fs::read(cfg.join(TEAM)).unwrap() == next.as_bytes());
    }
    assert_eq!(srv.hits.load(Ordering::SeqCst), 3);
    no_config_change(&conn);
    no_config_change(&observer);
    check_compat(cfg, compat);
    srv.handle.abort();
}

#[tokio::test]
async fn conditional_agent_permissions_survive_refresh() {
    use ref_config::Action::{Allow, Deny};

    for sample in [
        MergeSample::new(
            "A1", json!({}), json!({"agent":{"a":{"creatable":true}}}),
            &["mode", "a", "creatable"], |v| v["mode"]["a"]["creatable"] = json!(false),
        ),
        MergeSample::new(
            "A2", json!({"agent":{"a":{"spawn":true}}}),
            json!({"agent":{"a":{"spawn":true}},"mode":{"a":{"can_spawn":true}}}),
            &["agent", "a", "spawn"], |v| {
                v["agent"]["a"].as_object_mut().unwrap().remove("spawn");
            },
        ),
        MergeSample::new(
            "A3", json!({"mode":{"plan":{"disable":true}},"agent":{"plan":{}}}),
            json!({"agent":{"plan":{}}}), &["permission"],
            |v| v["permission"] = json!({"edit":"deny"}),
        ),
        MergeSample::new(
            "A4", json!({"agent":{"a":{}}}),
            json!({"agent":{"a":{}},"mode":{"a":{"disable":true}}}),
            &["mode", "a", "delay"], |v| v["mode"]["a"]["delay"] = json!(5),
        ),
    ] {
        let dir = dunce::canonicalize(temp_dir(sample.tag)).unwrap();
        let cfg = dir.join("config");
        let work = dir.join("work");
        let hub = make_hub_with_cfg_dir(&dir, &cfg);
        let check = |loaded: Config, moved: bool| match sample.tag {
            "A1" => assert_eq!(loaded.agents["a"].creatable, moved),
            "A2" => assert_eq!(loaded.agents["a"].can_spawn, moved),
            "A3" => {
                let edit = |path| loaded.permission_for("plan", "edit", path);
                assert_eq!(edit("x.md"), if moved { Allow } else { Deny });
                assert_eq!(edit("x.rs"), Deny);
                assert_eq!(edit("AGENTS.md"), Deny);
            }
            "A4" => assert_eq!(loaded.delay_for("a", "bash"), if moved { 0.0 } else { 5.0 }),
            _ => unreachable!(),
        };
        for (root, value, moved) in [
            ("old", &sample.draft, false),
            ("if-applied", &sample.hypothetical, true),
        ] {
            let control = dir.join(root);
            control_profile(&control, value);
            check(load_sample(&control, &work), moved);
        }
        check_candidate(&sample, &hub, &cfg, EditStatus::Conflict, async {
            check(load_sample(&cfg, &work), false);
        })
        .await;
    }
}

fn route_sample(tag: &'static str, p: &Mock, q: &Mock) -> MergeSample {
    // In particular, do not give these providers credentials or model options:
    // those introduce independent shared flows and mask the inheritance case.
    let mut base = json!({
        "proxy":"direct",
        "provider":{
            "p":{"api":"chat","options":{"baseURL":p.url},"models":{"m":{}}},
            "q":{"api":"chat","options":{"baseURL":q.url},"models":{"m":{}}}
        }
    });
    if tag != "R1" {
        base["model"] = json!("p/m");
    }
    match tag {
        "R1" => {
            base["agent"] = json!({"build":{"model":"p/m"},"a":{}});
            let mut next = base.clone();
            next["agent"][BUILD]["model"] = json!("q/m");
            MergeSample::new(tag, base, next, &["agent", "a", "prompt"], |v| {
                v["agent"]["a"]["prompt"] = json!(MARKER);
            })
        }
        "R2" | "R3" => {
            if tag == "R2" {
                base["agent"][BUILD]["model"] = Value::Null;
            } else {
                base["mode"][BUILD]["options"]["body"] = json!({"model":"u"});
            }
            let mut next = base.clone();
            if tag == "R2" {
                next["agent"][BUILD] = json!({});
            } else {
                next["agent"][BUILD]["body"] = json!({});
            }
            MergeSample::new(tag, base, next, &["agent", BUILD, "prompt"], |v| {
                v["agent"][BUILD]["prompt"] = json!(MARKER);
            })
        }
        "R4" | "R4-literal" => {
            let mut next = base.clone();
            next["model"] = json!("q/m");
            let text = if tag == "R4" { "{env:REF_TEST_SYNTHETIC_72E9}" } else { MARKER };
            MergeSample::new(tag, base, next, &["agent", "a", "description"], |v| {
                v["agent"]["a"]["description"] = json!(text);
            })
        }
        "R5" => {
            base["default_agent"] = json!("compaction");
            base["agent"]["a"] = json!({"model":"q/m","hidden":true});
            let mut next = base.clone();
            next["agent"]["a"]["hidden"] = json!(false);
            MergeSample::new(tag, base, next, &["instructions"], |v| {
                v["instructions"] = json!(["note"]);
            })
        }
        _ => unreachable!(),
    }
}

const GR_DELEGATE: &str = "delegate to t";

struct Receivers {
    p: Mock,
    q: Mock,
    spawn: Arc<std::sync::atomic::AtomicBool>,
    child_id: Mutex<Option<String>>,
}

impl Receivers {
    async fn new() -> Self {
        Self::new_for("a").await
    }

    async fn new_for(target: &'static str) -> Self {
        let spawn = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let once = spawn.clone();
        let reply: Handler = Arc::new(move |_, body| {
            if (target == "a" || m4_contains(body, "user", GR_DELEGATE))
                && once.swap(false, Ordering::SeqCst)
            {
                return Reply::Tools(vec![tool(
                    "spawn-1",
                    "create_session",
                    json!({
                        "purpose":"Delegate the synthetic task", "name":"worker", "agent":target,
                        "prompt":"child task", "must_report":false
                    }),
                )]);
            }
            Reply::Text("done".into())
        });
        let p = mock(reply.clone()).await;
        let q = mock(reply).await;
        assert!(p.url != q.url, "distinct receivers required");
        Self { p, q, spawn, child_id: Mutex::new(None) }
    }

    async fn check_turn(
        &self,
        hub: &Arc<ref_server::Hub>,
        work: &std::path::Path,
        tag: &str,
        hypothetical: bool,
    ) {
        let (receiver, other, model) = if hypothetical && tag != "R3" {
            (&self.q, &self.p, "q/m")
        } else {
            (&self.p, &self.q, "p/m")
        };
        // Each phase has a fresh Hub but uses exactly the same provider URLs.
        let start = receiver.count();
        let absent = other.count();
        let parent = if tag == "R5" {
            ref_server::ops::create_session(
                hub,
                ref_server::ops::CreateOpts {
                    cwd: work.to_string_lossy().into_owned(),
                    agent: None,
                    model: None,
                    name: Some(MAIN_SESSION.into()),
                    unique_suffix: false,
                    parent: None,
                    must_report: false,
                    goal: None,
                },
            )
            .await
            .unwrap()
        } else {
            session(hub, work, MAIN_SESSION, BUILD).await
        };
        let agent = if tag == "R5" && hypothetical { "a" } else { BUILD };
        assert_eq!(parent.info().agent, agent, "{tag}");
        assert_eq!(parent.info().model.key(), model, "{tag}");
        let loaded = parent.lock().cfg.clone();
        assert_eq!(loaded.default_model_for(agent).unwrap().key(), model);
        if tag == "R1" {
            assert!(loaded.model.is_none() && loaded.agents["a"].model.is_none());
            assert_eq!(loaded.default_model_for("a").unwrap().key(), "p/m");
        } else if tag == "R5" {
            assert_eq!(loaded.default_agent, "compaction");
        }
        self.spawn.store(tag == "R1", Ordering::SeqCst);
        prompt(hub, &parent, "perform the task");
        wait_idle(&parent).await;
        assert!(parent.info().last_error.is_none(), "{tag}: failed parent request");
        if tag == "R1" {
            wait_until("inheriting child", TIMEOUT, || {
                hub.infos().iter().any(|i| i.parent.as_ref() == Some(&parent.id))
            })
            .await;
            let child = hub.sessions().into_iter().find(|s| s.id != parent.id).unwrap();
            wait_idle(&child).await;
            let info = child.info();
            assert_eq!(info.agent, "a");
            assert!(!info.must_report && info.last_error.is_none());
            assert_eq!(info.model.key(), model);
        }

        // Mock excludes title calls. Inspect only this turn; never print a body.
        assert_eq!(other.count(), absent, "{tag}: unexpected receiver");
        let bodies = receiver.bodies();
        let sent = &bodies[start..];
        let marked: Vec<_> = sent
            .iter()
            .filter(|body| {
                body["messages"].as_array().unwrap().iter().any(|m| {
                    m["role"] == "system"
                        && m["content"].as_str().is_some_and(|s| s.contains(MARKER))
                })
            })
            .collect();
        assert_eq!(marked.len(), 1, "{tag}: missing or duplicated system data");
        let body = marked[0];
        let expected = if tag == "R3" && !hypothetical { "u" } else { "m" };
        assert!(body["model"] == expected, "{tag}: wrong wire model");
        let messages = body["messages"].as_array().unwrap();
        if tag == "R1" {
            assert!(sent.len() >= 2);
            assert!(messages.iter().any(|m| {
                m["role"] == "user" && m["content"].to_string().contains("child task")
            }));
        } else if tag.starts_with("R4") {
            let line = format!("- a: {MARKER}");
            assert!(messages.iter().any(|m| {
                m["role"] == "system" && m["content"].as_str().unwrap().contains(&line)
            }));
        }
    }
}

#[tokio::test]
async fn subscription_routes_do_not_move_prompts() {
    for tag in ["R1", "R2", "R3", "R4", "R4-literal", "R5"] {
        let dir = dunce::canonicalize(temp_dir(tag)).unwrap();
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        if tag == "R5" {
            std::fs::write(work.join("note"), MARKER).unwrap();
        }
        let mocks = Receivers::new().await;
        let sample = route_sample(tag, &mocks.p, &mocks.q);
        let make = |root: &std::path::Path| {
            let cfg = root.join("config");
            let mut opts = hub_options(Config::default(), root);
            opts.config_dir = Some(cfg.clone());
            opts.server_cwd = Some(work.clone());
            let project = work.clone();
            opts.config_loader = Arc::new(move |cwd| {
                assert_eq!(cwd, project.as_path());
                load_sample(&cfg, &project)
            });
            ref_server::Hub::new(opts)
        };
        for (name, value, moved) in [
            ("old", &sample.draft, false),
            ("if-applied", &sample.hypothetical, true),
        ] {
            let root = dir.join(name);
            control_profile(&root.join("config"), value);
            if tag == "R2" {
                std::fs::write(root.join("config/opencode.json"), COMPAT_LAYER).unwrap();
            }
            let hub = make(&root);
            mocks.check_turn(&hub, &work, tag, moved).await;
        }
        let hub = make(&dir);
        let cfg = dir.join("config");
        let before = (mocks.p.count(), mocks.q.count());
        check_candidate(&sample, &hub, &cfg, EditStatus::TrustRequired, async {
            assert_eq!((mocks.p.count(), mocks.q.count()), before);
            mocks.check_turn(&hub, &work, tag, false).await;
        })
        .await;
    }
}

fn m4_routes(p: &Mock, q: &Mock) -> Value {
    json!({
        "proxy":"direct",
        "provider":{
            "p":{"api":"chat","options":{"baseURL":p.url},"models":{"m":{}}},
            "q":{"api":"chat","options":{"baseURL":q.url},"models":{"m":{}}}
        }
    })
}

fn m4_sample(tag: &'static str, p: &Mock, q: &Mock) -> MergeSample {
    match tag {
        "a3_alias" => MergeSample::new(
            tag,
            json!({"mode":{"plan":{"disable":true}},"agent":{"plan":{}}}),
            json!({"mode":{"plan":{"disabled":true}},"agent":{"plan":{}}}),
            &["permission"], |v| v["permission"] = json!({"edit":"deny"}),
        ),
        "a4_alias" => MergeSample::new(
            tag,
            json!({"mode":{"a":{"disabled":true}},"agent":{"a":{}}}),
            json!({"mode":{"a":{"disable":true}},"agent":{"a":{}}}),
            &["mode", "a", "delay"], |v| v["mode"]["a"]["delay"] = json!(5),
        ),
        "a4_lower" => MergeSample::new(
            tag,
            json!({"mode":{"a":{"disable":true}},"agent":{"a":{}}}),
            json!({"mode":{"a":{}},"agent":{"a":{}}}),
            &["delay"], |v| v["delay"] = json!({"bash":5}),
        ),
        "spawn_mask" => MergeSample::new(
            tag,
            json!({"agent":{"a":{"spawn":true}}}),
            json!({"agent":{"a":{"spawn":true}},"mode":{"a":{"can_spawn":true}}}),
            &["agent", "a", "spawn"], |v| v["agent"]["a"]["spawn"] = json!(false),
        ),
        "fallback_lower" | "fallback_hide" | "default_mask" => {
            let mut base = m4_routes(p, q);
            base["model"] = json!("p/m");
            if tag == "default_mask" {
                base["default_agent"] = json!(BUILD);
                base["agent"] = json!({"build":{"model":null},"a":{}});
            } else {
                base["agent"]["a"] = json!({"model":"q/m","hidden":tag == "fallback_lower"});
            }
            let mut next = base.clone();
            if tag == "default_mask" {
                next["default_agent"] = json!("a");
            } else {
                next["agent"]["a"]["hidden"] = json!(tag == "fallback_hide");
            }
            MergeSample::new(tag, base, next, &["instructions"], |v| {
                v["instructions"] = json!(["note"]);
            })
        }
        "reload_child" | "reload_disabled" | "variant_wire" => {
            let mut base = m4_routes(p, q);
            base["agent"][BUILD]["model"] = json!("p/m");
            if tag == "variant_wire" {
                base["provider"]["p"]["models"] = json!({
                    "m":{"variants":{"v":{}}},
                    "z":{"variants":{"v":{"body":{"model":"u"}}}}
                });
            } else {
                base["agent"]["a"] = json!({});
                base["agent"]["x"] = json!({"model":"q/m","can_spawn":true});
                if tag == "reload_disabled" {
                    base["default_agent"] = json!(BUILD);
                    base["agent"][BUILD]["disable"] = json!(false);
                }
            }
            let mut next = base.clone();
            match tag {
                "reload_child" => {
                    next["agent"].as_object_mut().unwrap().remove("a");
                }
                "reload_disabled" => next["agent"]["a"]["disable"] = json!(true),
                _ => next["agent"][BUILD]["model"] = json!("p/z"),
            }
            MergeSample::new(tag, base, next, &["agent", BUILD, "prompt"], |v| {
                v["agent"][BUILD]["prompt"] = json!(MARKER);
            })
        }
        "narrow_spawn" => {
            let base = json!({"agent":{"build":{"can_spawn":true},"a":{"description":"label"}}});
            let mut next = base.clone();
            next["retry"] = json!({"max_delay":2});
            MergeSample::new(tag, base, next, &["agent", BUILD, "can_spawn"], |v| {
                v["agent"][BUILD]["can_spawn"] = json!(false);
            })
        }
        _ => unreachable!(),
    }
}

fn gr_sample(tag: &'static str, p: &Mock, q: &Mock) -> MergeSample {
    let mut base = m4_routes(p, q);
    match tag {
        "alias_provider" | "alias_variant" | "lower_top" => {
            base["model"] = json!("p/m");
            base["mode"][BUILD] = json!({"model":"p/m"});
            if tag != "lower_top" {
                base["mode"][BUILD]["disabled"] = json!(true);
            }
            base["agent"][BUILD] = json!({});
            if tag == "alias_variant" {
                base["provider"]["p"]["models"] = json!({
                    "m":{"variants":{"v":{}}},
                    "z":{"variants":{"v":{"body":{"model":"u"}}}}
                });
            }
        }
        "fallback_child" => {
            base["agent"] = json!({
                "build":{"model":"p/m"},
                "a":{"model":"q/m","can_spawn":true,"hidden":true},
                "t":{}
            });
        }
        "reload_variant" => {
            base["agent"][BUILD]["model"] = json!("p/m");
            let model = json!({
                "options":{"body":{"model":"u"}},
                "variants":{"v":{"body":{"model":"m"}}}
            });
            base["provider"]["p"]["models"] = json!({"m":model,"z":model});
        }
        "reload_parent" => {
            base["default_agent"] = json!(BUILD);
            base["agent"] = json!({"build":{"disable":false,"model":"p/m"},"t":{},"x":{}});
        }
        _ => unreachable!(),
    }
    let mut next = base.clone();
    match tag {
        "alias_provider" => next["mode"][BUILD]["model"] = json!("q/m"),
        "alias_variant" => next["mode"][BUILD]["model"] = json!("p/z"),
        "lower_top" => next["model"] = json!("q/m"),
        "fallback_child" => next["agent"]["a"]["hidden"] = json!(false),
        "reload_variant" => next["agent"][BUILD]["model"] = json!("p/z"),
        "reload_parent" => {
            next["agent"].as_object_mut().unwrap().remove("x");
        }
        _ => unreachable!(),
    }
    let path: &'static [&str] = if matches!(tag, "fallback_child" | "reload_parent") {
        &["agent", "t", "prompt"]
    } else {
        &["agent", BUILD, "prompt"]
    };
    MergeSample::new(tag, base, next, path, |v| {
        v["agent"][path[1]]["prompt"] = json!(MARKER);
    })
}

fn m4_hub(root: &std::path::Path, work: &std::path::Path) -> Arc<ref_server::Hub> {
    let cfg = root.join("config");
    let project = work.to_path_buf();
    let mut opts = hub_options(Config::default(), root);
    opts.config_dir = Some(cfg.clone());
    opts.server_cwd = Some(project.clone());
    opts.config_loader = Arc::new(move |cwd| {
        assert!(cwd == project.as_path());
        load_sample(&cfg, &project)
    });
    ref_server::Hub::new(opts)
}

fn m4_rules(tag: &str, loaded: Config, applied: bool, lower: bool) {
    use ref_config::Action::{Allow, Deny};

    match tag {
        "a3_alias" => {
            assert!(loaded.agents.contains_key("plan"));
            let edit = |path| loaded.permission_for("plan", "edit", path);
            assert_eq!(edit("x.md"), if lower && applied { Allow } else { Deny });
            assert_eq!(edit("x.rs"), Deny);
            assert_eq!(edit("AGENTS.md"), Deny);
        }
        "a4_alias" | "a4_lower" => {
            assert!(loaded.agents.contains_key("a"));
            // Without K both spellings disable mode; the other case keeps global delay.
            let delayed = if tag == "a4_alias" { lower && !applied } else { !lower || !applied };
            assert_eq!(loaded.delay_for("a", "bash"), if delayed { 5.0 } else { 0.0 });
        }
        "spawn_mask" => assert_eq!(loaded.agents["a"].can_spawn, lower && applied),
        _ => unreachable!(),
    }
}

fn m4_contains(body: &Value, role: &str, text: &str) -> bool {
    body["messages"].as_array().unwrap().iter().any(|m| {
        m["role"] == role && m["content"].as_str().is_some_and(|s| s.contains(text))
    })
}

impl Receivers {
    // Check exactly this ordinary turn, not earlier traffic or automatic title calls.
    async fn m4_request(
        &self,
        hub: &Arc<ref_server::Hub>,
        s: &Arc<ref_server::session::Session>,
        wire: &str,
        system: &str,
        present: bool,
    ) {
        let (receiver, other) = match s.info().model.provider.as_str() {
            "p" => (&self.p, &self.q),
            "q" => (&self.q, &self.p),
            _ => panic!("unexpected provider"),
        };
        let start = receiver.count();
        let absent = other.count();
        let task = if s.lock().messages.is_empty() {
            "continue the synthetic task"
        } else {
            "continue the synthetic task after reload"
        };
        prompt(hub, s, task);
        wait_until("ordinary turn", TIMEOUT, || s.lock().run.is_none()).await;
        assert!(s.info().last_error.is_none());
        assert_eq!(other.count(), absent);
        let bodies = receiver.bodies();
        let [body] = &bodies[start..] else {
            panic!("expected one ordinary request");
        };
        assert!(body["model"] == wire, "wrong wire model");
        assert!(m4_contains(body, "user", task));
        assert_eq!(m4_contains(body, "system", system), present);
    }

    async fn m4_turn(
        &self,
        hub: &Arc<ref_server::Hub>,
        work: &std::path::Path,
        tag: &str,
        hypothetical: bool,
    ) {
        let lower = hub.opts.config_dir.as_ref().unwrap().join("opencode.json").is_file();
        let fallback = matches!(tag, "fallback_lower" | "fallback_hide");
        let use_a = match tag {
            "fallback_lower" => lower && hypothetical,
            "fallback_hide" => lower && !hypothetical,
            "default_mask" => hypothetical,
            "variant_wire" | "reload_child" | "reload_disabled" => false,
            _ => unreachable!(),
        };
        let agent = if use_a { "a" } else { BUILD };
        let variant = tag == "variant_wire" && lower;
        let z = tag == "variant_wire" && hypothetical;
        let model = if z {
            "p/z"
        } else if lower && use_a {
            "q/m"
        } else {
            "p/m"
        };
        let wire = match (z, variant) {
            (true, true) => "u",
            (true, false) => "z",
            _ => "m",
        };
        let s = ref_server::ops::create_session(
            hub,
            ref_server::ops::CreateOpts {
                cwd: work.to_string_lossy().into_owned(),
                agent: (!fallback && tag != "default_mask").then(|| BUILD.into()),
                model: None,
                name: Some(MAIN_SESSION.into()),
                unique_suffix: false,
                parent: None,
                must_report: false,
                goal: None,
            },
        )
        .await
        .unwrap_or_else(|_| panic!("{tag}: session creation failed"));
        let info = s.info();
        assert!(info.agent == agent && info.model.key() == model, "{tag}: wrong selection");
        assert!(info.model.variant.as_deref() == variant.then_some("v"));
        let cfg = s.lock().cfg.clone();
        let default = if fallback && lower { "compaction" } else { agent };
        assert!(cfg.default_agent == default);
        assert!(cfg.default_model_for(agent).as_ref() == Some(&info.model));
        self.m4_request(hub, &s, wire, MARKER, true).await;
    }

    async fn m4_spawn(&self, hub: &Arc<ref_server::Hub>, work: &std::path::Path) {
        let creator = session(hub, work, "creator", "x").await;
        assert!(creator.info().agent == "x" && creator.info().model.key() == "q/m");
        let cfg = creator.lock().cfg.clone();
        assert!(cfg.model.is_none() && cfg.agents["a"].model.is_none());
        assert!(cfg.default_model_for("a").unwrap().key() == "p/m");
        let start = self.q.count();
        let absent = self.p.count();
        self.spawn.store(true, Ordering::SeqCst);
        prompt(hub, &creator, "delegate to a");
        wait_until("creator turn", TIMEOUT, || creator.lock().run.is_none()).await;
        assert!(creator.info().last_error.is_none());
        let mut children = hub
            .sessions()
            .into_iter()
            .filter(|s| s.info().parent.as_ref() == Some(&creator.id));
        let child = children.next().expect("missing spawned child");
        assert!(children.next().is_none());
        wait_until("spawned turn", TIMEOUT, || child.lock().run.is_none()).await;
        let info = child.info();
        assert!(info.agent == "a" && info.model.key() == "q/m");
        assert!(child.lock().model_explicit);
        assert!(!info.must_report && info.last_error.is_none());
        assert_eq!(self.p.count(), absent);
        let bodies = self.q.bodies();
        let sent = &bodies[start..];
        assert!(sent.len() >= 2 && m4_contains(&sent[0], "user", "delegate to a"));
        assert!(sent.iter().all(|b| b["model"] == "m" && !m4_contains(b, "system", MARKER)));
        assert_eq!(sent.iter().filter(|b| m4_contains(b, "user", "child task")).count(), 1);
        assert!(self.child_id.lock().unwrap().replace(info.id).is_none());
    }

    async fn m4_reload(&self, hub: &Arc<ref_server::Hub>, moved: bool) {
        let id = self.child_id.lock().unwrap().take().unwrap();
        let original = hub.session(&id).unwrap();
        assert!(original.info().agent == "a" && original.info().model.key() == "q/m");
        assert!(original.lock().model_explicit);
        let before = (self.p.count(), self.q.count());
        assert!(ref_server::ops::reload_all(hub, None).await.is_ok());
        assert_eq!((self.p.count(), self.q.count()), before);
        let child = hub.session(&id).unwrap();
        assert!(Arc::ptr_eq(&original, &child));
        let info = child.info();
        let agent = if moved { BUILD } else { "a" };
        assert!(info.agent == agent);
        assert!(info.model.key() == "q/m" && child.lock().model_explicit);
        assert_eq!(child.lock().cfg.agents.contains_key("a"), !moved);
        self.m4_request(hub, &child, "m", MARKER, moved).await;
    }
}

fn gr_selection(s: &Session, agent: &str, key: &str, variant: Option<&str>, explicit: bool) {
    let info = s.info();
    assert!(info.agent == agent, "wrong agent");
    assert!(info.model.key() == key, "wrong base model");
    assert!(info.model.variant.as_deref() == variant, "wrong variant");
    assert_eq!(s.lock().model_explicit, explicit, "wrong explicit bit");
}

fn gr_child_config(parent: &Session, can_spawn: bool, inherit: bool) {
    let cfg = parent.lock().cfg.clone();
    let agent = parent.info().agent;
    assert_eq!(cfg.agents[&agent].can_spawn, can_spawn);
    assert!(!cfg.tool_disabled(&agent, "create_session"));
    assert!(cfg.agents["t"].creatable);
    assert!(cfg.default_model_for("t") == ref_proto::ModelRef::parse("p/m"));
    if inherit {
        assert!(cfg.model.is_none() && cfg.agents["t"].model.is_none());
    } else {
        assert!(cfg.model.is_some() ^ cfg.agents["t"].model.is_some());
    }
}

fn gr_has_spawn(body: &Value) -> bool {
    body["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "create_session")
}

impl Receivers {
    fn counts(&self) -> (usize, usize) {
        (self.p.count(), self.q.count())
    }

    async fn gr_direct(
        &self,
        hub: &Arc<Hub>,
        work: &Path,
        key: &str,
        variant: Option<&str>,
        wire: &str,
    ) {
        let s = session(hub, work, MAIN_SESSION, BUILD).await;
        gr_selection(&s, BUILD, key, variant, false);
        self.m4_request(hub, &s, wire, MARKER, true).await;
    }

    async fn gr_spawn_t(
        &self,
        hub: &Arc<Hub>,
        parent: &Arc<Session>,
        child_key: &str,
        explicit: bool,
    ) {
        let (p, q) = self.counts();
        let task = GR_DELEGATE;
        assert!(!self.spawn.swap(true, Ordering::SeqCst));
        prompt(hub, parent, task);
        wait_until("GR parent turn", TIMEOUT, || parent.lock().run.is_none()).await;
        assert!(parent.info().last_error.is_none() && !self.spawn.load(Ordering::SeqCst));
        let mut children = hub
            .sessions()
            .into_iter()
            .filter(|s| s.info().parent.as_ref() == Some(&parent.id));
        let child = children.next().expect("GR missing child");
        assert!(children.next().is_none(), "GR duplicate child");
        wait_until("GR child turn", TIMEOUT, || child.lock().run.is_none()).await;
        gr_selection(&child, "t", child_key, None, explicit);
        assert!(!child.info().must_report && child.info().last_error.is_none());

        // Only the child has the child task in a user message. The parent's
        // continuation may repeat the tool arguments, but must not see t's prompt.
        let parent_key = parent.info().model.key();
        let mut child_requests = 0;
        for (key, bodies, start) in [("p/m", self.p.bodies(), p), ("q/m", self.q.bodies(), q)] {
            let sent = &bodies[start..];
            if key == parent_key {
                let first = sent.first().expect("GR missing parent request");
                assert!(m4_contains(first, "user", task) && gr_has_spawn(first));
            }
            for body in sent {
                assert!(body["model"] == "m", "GR wrong spawn wire model");
                if m4_contains(body, "user", "child task") {
                    assert!(
                        key == child_key && m4_contains(body, "system", MARKER),
                        "GR wrong child receiver or missing prompt"
                    );
                    assert!(!m4_contains(body, "user", task));
                    child_requests += 1;
                } else {
                    assert!(
                        key == parent_key && m4_contains(body, "user", task),
                        "GR wrong parent receiver"
                    );
                    assert!(!body.to_string().contains(MARKER), "GR leaked child prompt to parent");
                }
            }
        }
        assert_eq!(child_requests, 1, "GR child request count");
    }

    async fn gr_x_turn(&self, hub: &Arc<Hub>, s: &Arc<Session>) {
        gr_selection(s, "x", "q/m", None, true);
        gr_child_config(s, false, true);
        let start = self.q.count();
        self.m4_request(hub, s, "m", MARKER, false).await;
        let body = &self.q.bodies()[start];
        assert!(!gr_has_spawn(body) && !body.to_string().contains(MARKER));
    }

    async fn gr_before(&self, hub: &Arc<Hub>, work: &Path, tag: &str) -> Arc<Session> {
        if tag == "reload_parent" {
            let build = session(hub, work, MAIN_SESSION, BUILD).await;
            gr_selection(&build, BUILD, "p/m", None, false);
            gr_child_config(&build, true, true);
            self.gr_spawn_t(hub, &build, "p/m", true).await;

            let x = ref_server::ops::create_session(
                hub,
                ref_server::ops::CreateOpts {
                    cwd: work.to_string_lossy().into_owned(),
                    agent: Some("x".into()),
                    model: ref_proto::ModelRef::parse("q/m"),
                    name: Some("explicit".into()),
                    unique_suffix: false,
                    parent: None,
                    must_report: false,
                    goal: None,
                },
            )
            .await
            .unwrap_or_else(|_| panic!("GR explicit parent creation failed"));
            self.gr_x_turn(hub, &x).await;
            return x;
        }

        let s = session(hub, work, MAIN_SESSION, BUILD).await;
        gr_selection(&s, BUILD, "p/m", None, false);
        if tag == "reload_variant" {
            let req = Request::SetVariant {
                session_id: s.id.clone(),
                variant: Some("v".into()),
            };
            let _ = call(hub, &client(hub), req).await;
            gr_selection(&s, BUILD, "p/m", Some("v"), false);
        } else {
            assert!(tag == "plain");
        }
        self.m4_request(hub, &s, "m", MARKER, true).await;
        s
    }

    async fn gr_after(&self, hub: &Arc<Hub>, original: &Arc<Session>, tag: &str, moved: bool) {
        let before = self.counts();
        assert!(ref_server::ops::reload_all(hub, None).await.is_ok(), "GR reload failed");
        assert_eq!(self.counts(), before, "GR unexpected reload traffic");
        let s = hub.session(&original.id).expect("GR lost session");
        assert!(Arc::ptr_eq(original, &s), "GR replaced session");
        if tag == "reload_parent" {
            assert_eq!(s.lock().cfg.agents.contains_key("x"), !moved);
            if moved {
                gr_selection(&s, BUILD, "q/m", None, true);
                gr_child_config(&s, true, true);
                self.gr_spawn_t(hub, &s, "q/m", true).await;
            } else {
                self.gr_x_turn(hub, &s).await;
            }
            return;
        }
        let variant = (tag == "reload_variant" && !moved).then_some("v");
        let key = if moved { "p/z" } else { "p/m" };
        gr_selection(&s, BUILD, key, variant, false);
        let wire = match (tag, moved) {
            ("reload_variant", true) => "u",
            ("plain", true) => "z",
            _ => "m",
        };
        self.m4_request(hub, &s, wire, MARKER, true).await;
    }
}

async fn m4_narrow_case(
    sample: &MergeSample,
    mocks: &Receivers,
    dir: &std::path::Path,
    work: &std::path::Path,
) {
    for (name, value, enabled) in [("base", &sample.base, true), ("draft", &sample.draft, false)] {
        let cfg = dir.join(name);
        control_profile(&cfg, value);
        let loaded = load_sample(&cfg, work);
        assert!(loaded.default_agent == BUILD);
        assert_eq!(loaded.agents[BUILD].can_spawn, enabled);

        // Add providers only in separate request controls, never to the subscription.
        let root = dir.join(format!("routed-{name}"));
        let mut routed = m4_routes(&mocks.p, &mocks.q);
        routed["agent"] = value["agent"].clone();
        control_profile(&root.join("config"), &routed);
        let hub = m4_hub(&root, work);
        let s = session(&hub, work, MAIN_SESSION, BUILD).await;
        assert!(s.info().model.key() == "p/m");
        let start = mocks.p.count();
        mocks.m4_request(&hub, &s, "m", "- a: label", enabled).await;
        let bodies = mocks.p.bodies();
        let tools = bodies[start]["tools"].as_array().unwrap();
        assert_eq!(tools.iter().any(|t| t["function"]["name"] == "create_session"), enabled);
    }

    let reply = Arc::new(Mutex::new(MockResp::ok_json(
        sample.base.to_string(), Some(OLD_TAG), Some(OLD_DATE),
    )));
    let source = reply.clone();
    let srv = start_http_server(Arc::new(move |_| source.lock().unwrap().clone())).await;
    let cfg = dir.join("config");
    let hub = m4_hub(dir, work);
    let conn = client(&hub);
    let initial = info(call(&hub, &conn, create_team(&srv.base)).await);
    assert!(initial.parsed == sample.base);
    assert!(initial.subscription_edits.as_ref().unwrap().changes.is_empty());
    let select = Request::SelectConfigFile { file: TEAM.into(), cwd: None };
    let _ = call(&hub, &conn, select).await;
    let req = save(&initial, &sample.draft.to_string(), vec![]);
    let saved = match ref_server::api::handle(&hub, &conn, req).await {
        Ok(value) => info(value),
        Err(err) => {
            assert_private(&err.message);
            assert_eq!(err.code, Some(ref_proto::ERR_CONFIG_TRUST_REQUIRED));
            panic!("M4_INITIAL_SAVE_TRUST_REQUIRED: narrow_spawn");
        }
    };
    assert!(saved.files.iter().any(|f| f.active && f.file == TEAM));
    assert!(saved.parsed == sample.draft);
    let edits = saved.subscription_edits.as_ref().unwrap();
    assert_eq!(edits.status, EditStatus::Ready);
    assert_eq!(edits.changes.len(), 1);
    let id = edits.changes[0].id.as_ref().unwrap();
    assert!(!id.is_empty() && !edits.changes[0].blocked);
    let old = team_state(&cfg);
    let patch = &old["record"]["patch"];
    assert_eq!(patch.as_array().unwrap().len(), 1);
    assert!(patch[0]["id"] == id.as_str() && patch[0]["path"] == json!(sample.path));
    assert!(patch[0]["action"]["Put"] == "false");
    assert!(!load_sample(&cfg, work).agents[BUILD].can_spawn);

    let next = sample.next.to_string();
    *reply.lock().unwrap() = MockResp::ok_json(next.clone(), Some(NEW_TAG), Some(NEW_DATE));
    let refreshed = info(call(&hub, &conn, refresh()).await);
    let got = info(call(&hub, &conn, get_team()).await);
    for view in [&refreshed, &got] {
        assert!(view.parsed == sample.hypothetical);
        assert_ne!(revision(view), revision(&saved));
        let edits = view.subscription_edits.as_ref().unwrap();
        assert_eq!(edits.status, EditStatus::Ready);
        assert_eq!(edits.changes.len(), 1);
        assert!(edits.changes[0].id.as_ref() == Some(id) && !edits.changes[0].blocked);
    }
    let state = team_state(&cfg);
    assert!(state["record"]["base"] == next && state["record"]["patch"] == *patch);
    assert!(state["record"]["candidate"].is_null());
    assert!(std::fs::read(cfg.join(TEAM)).unwrap() == got.raw_text.as_bytes());
    let loaded = load_sample(&cfg, work);
    assert!(!loaded.agents[BUILD].can_spawn && loaded.default_agent == BUILD);
    assert_eq!(loaded.retry_max_delay, 2);
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    srv.handle.abort();
}

async fn gr_parent(
    hub: &Arc<Hub>,
    work: &Path,
    mocks: &Receivers,
    agent: &str,
    parent_key: &str,
    inherit: bool,
) {
    // The expected agent is not an input to resolution.
    let parent = ref_server::ops::create_session(
        hub,
        ref_server::ops::CreateOpts {
            cwd: work.to_string_lossy().into_owned(),
            agent: None,
            model: None,
            name: Some(MAIN_SESSION.into()),
            unique_suffix: false,
            parent: None,
            must_report: false,
            goal: None,
        },
    )
    .await
    .unwrap_or_else(|_| panic!("GR implicit parent creation failed"));
    gr_selection(&parent, agent, parent_key, None, false);
    let cfg = parent.lock().cfg.clone();
    let lower = hub.opts.config_dir.as_ref().unwrap().join("opencode.json").is_file();
    assert!(cfg.default_agent == if lower { "compaction" } else { BUILD });
    gr_child_config(&parent, true, inherit);
    let child_key = if inherit { parent_key } else { "p/m" };
    mocks.gr_spawn_t(hub, &parent, child_key, inherit).await;
}

async fn gr_fresh(
    hub: &Arc<Hub>,
    work: &Path,
    mocks: &Receivers,
    tag: &str,
    lower: bool,
    applied: bool,
) {
    let moved = lower && applied;
    match tag {
        "alias_provider" | "lower_top" => {
            let key = if moved { "q/m" } else { "p/m" };
            mocks.gr_direct(hub, work, key, None, "m").await;
        }
        "alias_variant" => {
            let (key, wire) = if moved { ("p/z", "u") } else { ("p/m", "m") };
            mocks.gr_direct(hub, work, key, lower.then_some("v"), wire).await;
        }
        "fallback_child" => {
            let (agent, key) = if moved { ("a", "q/m") } else { (BUILD, "p/m") };
            gr_parent(hub, work, mocks, agent, key, true).await;
        }
        _ => unreachable!(),
    }
}

fn gr_control(root: &Path, work: &Path, value: &Value, compat: Option<&str>) -> Arc<Hub> {
    let cfg = root.join("config");
    control_profile(&cfg, value);
    if let Some(text) = compat {
        std::fs::write(cfg.join("opencode.json"), text).unwrap();
    }
    check_compat(&cfg, compat);
    m4_hub(root, work)
}

async fn gr_reload_control(
    root: &Path,
    work: &Path,
    mocks: &Receivers,
    sample: &MergeSample,
    moved: bool,
) {
    let cfg = root.join("config");
    let hub = gr_control(root, work, &sample.draft, None);
    let s = mocks.gr_before(&hub, work, sample.tag).await;
    if moved {
        std::fs::write(cfg.join(TEAM), sample.hypothetical.to_string()).unwrap();
    }
    mocks.gr_after(&hub, &s, sample.tag, moved).await;
    check_compat(&cfg, None);
}

async fn gr_case(tag: &'static str) {
    let dir = dunce::canonicalize(temp_dir(tag)).unwrap();
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mocks = Receivers::new_for("t").await;
    let sample = gr_sample(tag, &mocks.p, &mocks.q);
    let reload = matches!(tag, "reload_variant" | "reload_parent");
    for (name, applied) in [("old", false), ("if-applied", true)] {
        let root = dir.join(name);
        if reload {
            gr_reload_control(&root, &work, &mocks, &sample, applied).await;
        } else {
            let value = if applied { &sample.hypothetical } else { &sample.draft };
            let compat = compat_for(tag).unwrap();
            for layer in [Some(compat), None] {
                let lower = layer.is_some();
                let control = root.join(if lower { "lower" } else { "bare" });
                let hub = gr_control(&control, &work, value, layer);
                gr_fresh(&hub, &work, &mocks, tag, lower, applied).await;
                check_compat(&control.join("config"), layer);
            }
        }
    }

    let cfg = dir.join("config");
    let hub = m4_hub(&dir, &work);
    let mut original = None;
    let mut counts = mocks.counts();
    check_candidate_with(
        &sample,
        &hub,
        &cfg,
        EditStatus::TrustRequired,
        async {
            assert_eq!(mocks.counts(), counts, "GR traffic before refresh");
            if reload {
                original = Some(mocks.gr_before(&hub, &work, tag).await);
                counts = mocks.counts();
            }
        },
        async {},
    )
    .await;
    // reload_all broadcasts: only run the next turn after all silence checks.
    assert_eq!(mocks.counts(), counts, "GR traffic during candidate handling");
    let held = disk(&cfg);
    if let Some(s) = original {
        mocks.gr_after(&hub, &s, tag, false).await;
    } else {
        gr_fresh(&hub, &work, &mocks, tag, true, false).await;
    }
    assert!(held == disk(&cfg), "GR old route modified candidate");
    check_compat(&cfg, compat_for(tag));
}

#[tokio::test]
async fn gr_alias_provider() {
    gr_case("alias_provider").await;
}

#[tokio::test]
async fn gr_alias_variant() {
    gr_case("alias_variant").await;
}

#[tokio::test]
async fn gr_lower_top() {
    gr_case("lower_top").await;
}

#[tokio::test]
async fn gr_fallback_child() {
    gr_case("fallback_child").await;
}

#[tokio::test]
async fn gr_reload_variant() {
    gr_case("reload_variant").await;
}

#[tokio::test]
async fn gr_reload_parent() {
    gr_case("reload_parent").await;
}

#[tokio::test]
async fn gr_route_controls() {
    let dir = dunce::canonicalize(temp_dir("gr-controls")).unwrap();
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mocks = Receivers::new_for("t").await;
    let sample = |tag| gr_sample(tag, &mocks.p, &mocks.q);
    let alias = sample("alias_variant");
    let provider = sample("alias_provider");
    let parent = sample("fallback_child");
    let reload = sample("reload_variant");
    let null = r#"{"mode":{"build":{"disable":null}}}"#;
    let null_v = r#"{"mode":{"build":{"disable":null}},"agent":{"build":{"variant":"v"}}}"#;
    for (name, applied) in [("old", false), ("if-applied", true)] {
        let root = dir.join(name);
        let (key, wire) = if applied { ("p/z", "z") } else { ("p/m", "m") };
        let value = if applied { &alias.hypothetical } else { &alias.draft };
        for (case, layer, expected, variant, model) in [
            ("primary", compat_for("alias_provider").unwrap(), key, None, wire),
            ("variant", compat_for("variant_wire").unwrap(), "p/m", None, "m"),
            ("null", null, key, None, wire),
            ("null-v", null_v, key, Some("v"), if applied { "u" } else { "m" }),
        ] {
            let control = root.join(case);
            let hub = gr_control(&control, &work, value, Some(layer));
            if case == "variant" {
                let cfg = load_sample(&control.join("config"), &work);
                assert!(cfg.agents[BUILD].model.is_none());
                assert!(cfg.agents[BUILD].variant.as_deref() == Some("v"));
            }
            mocks.gr_direct(&hub, &work, expected, variant, model).await;
            check_compat(&control.join("config"), Some(layer));
        }
        let control = root.join("null-provider");
        let value = if applied { &provider.hypothetical } else { &provider.draft };
        let hub = gr_control(&control, &work, value, Some(null));
        let (agent, parent_key) = if applied { ("a", "q/m") } else { (BUILD, "p/m") };
        mocks.gr_direct(&hub, &work, parent_key, None, "m").await;
        check_compat(&control.join("config"), Some(null));

        // Keep the fallback parent switch, but remove the child's dependence on it.
        let layer = compat_for(parent.tag);
        for top in [false, true] {
            let mut fixed = if applied {
                parent.hypothetical.clone()
            } else {
                parent.draft.clone()
            };
            if top {
                fixed["model"] = json!("p/m");
            } else {
                fixed["agent"]["t"]["model"] = json!("p/m");
            }
            let control = root.join(if top { "top" } else { "own" });
            let hub = gr_control(&control, &work, &fixed, layer);
            let cfg = load_sample(&control.join("config"), &work);
            assert_eq!(cfg.model.is_some(), top);
            assert_eq!(cfg.agents["t"].model.is_some(), !top);
            gr_parent(&hub, &work, &mocks, agent, parent_key, false).await;
            check_compat(&control.join("config"), layer);
        }

        // Fresh defaults on both tables send u, unlike the hand-selected turn.
        let value = if applied { &reload.hypothetical } else { &reload.draft };
        let hub = gr_control(&root.join("fresh"), &work, value, None);
        mocks.gr_direct(&hub, &work, key, None, "u").await;
    }
    gr_reload_control(&dir.join("retain"), &work, &mocks, &reload, false).await;
    let mut plain = reload;
    plain.tag = "plain";
    for value in [&mut plain.base, &mut plain.draft, &mut plain.next, &mut plain.hypothetical] {
        value["provider"]["p"]["models"] = json!({"m":{},"z":{}});
    }
    gr_reload_control(&dir.join("plain"), &work, &mocks, &plain, true).await;
}

async fn m4_case(tag: &'static str) {
    let dir = dunce::canonicalize(temp_dir(tag)).unwrap();
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mocks = Receivers::new().await;
    let sample = m4_sample(tag, &mocks.p, &mocks.q);
    if tag == "narrow_spawn" {
        m4_narrow_case(&sample, &mocks, &dir, &work).await;
        return;
    }
    let cfg = dir.join("config");
    let hub = m4_hub(&dir, &work);
    if matches!(tag, "reload_child" | "reload_disabled") {
        for (name, moved) in [("old", false), ("if-applied", true)] {
            let root = dir.join(name);
            let control = root.join("config");
            control_profile(&control, &sample.draft);
            let live = m4_hub(&root, &work);
            mocks.m4_turn(&live, &work, tag, false).await;
            mocks.m4_spawn(&live, &work).await;
            let direct = if tag == "reload_child" && moved {
                // No inherited model: the direct session follows build's default p.
                let s = session(&live, &work, "direct", "a").await;
                assert!(s.info().agent == "a" && s.info().model.key() == "p/m");
                assert!(!s.lock().model_explicit);
                mocks.m4_request(&live, &s, "m", MARKER, false).await;
                Some(s)
            } else {
                None
            };
            if moved {
                std::fs::write(control.join(TEAM), sample.hypothetical.to_string()).unwrap();
            }
            mocks.m4_reload(&live, moved).await;
            if let Some(s) = direct {
                assert!(s.info().agent == BUILD && s.info().model.key() == "p/m");
                assert!(!s.lock().model_explicit);
                mocks.m4_request(&live, &s, "m", MARKER, true).await;
            }
        }
        let mut counts = None;
        check_candidate_with(
            &sample, &hub, &cfg, EditStatus::TrustRequired,
            async {
                mocks.m4_turn(&hub, &work, tag, false).await;
                mocks.m4_spawn(&hub, &work).await;
                counts = Some((mocks.p.count(), mocks.q.count()));
            },
            async {},
        )
        .await;
        assert_eq!(counts, Some((mocks.p.count(), mocks.q.count())));
        // reload_all broadcasts, so run it outside the silent refresh/preview checks.
        let held = disk(&cfg);
        mocks.m4_reload(&hub, false).await;
        assert!(held == disk(&cfg));
        return;
    }

    let rules = matches!(tag, "a3_alias" | "a4_alias" | "a4_lower" | "spawn_mask");
    if matches!(tag, "fallback_lower" | "fallback_hide" | "default_mask") {
        std::fs::write(work.join("note"), MARKER).unwrap();
    }
    let compat = compat_for(tag).unwrap();
    for (name, value, applied) in [
        ("old", &sample.draft, false),
        ("if-applied", &sample.hypothetical, true),
    ] {
        for layer in [Some(compat), None] {
            let root = dir.join(name).join(if layer.is_some() { "lower" } else { "bare" });
            let control = root.join("config");
            control_profile(&control, value);
            if let Some(text) = layer {
                std::fs::write(control.join("opencode.json"), text).unwrap();
            }
            check_compat(&control, layer);
            if rules {
                m4_rules(tag, load_sample(&control, &work), applied, layer.is_some());
            } else {
                mocks.m4_turn(&m4_hub(&root, &work), &work, tag, applied).await;
            }
            check_compat(&control, layer);
        }
    }
    let expected = if rules { EditStatus::Conflict } else { EditStatus::TrustRequired };
    let before = (mocks.p.count(), mocks.q.count());
    check_candidate(&sample, &hub, &cfg, expected, async {
        assert_eq!((mocks.p.count(), mocks.q.count()), before);
        if rules {
            m4_rules(tag, load_sample(&cfg, &work), false, true);
        } else {
            mocks.m4_turn(&hub, &work, tag, false).await;
        }
    })
    .await;
}

#[tokio::test]
async fn m4_a3_alias() {
    m4_case("a3_alias").await;
}

#[tokio::test]
async fn m4_a4_alias() {
    m4_case("a4_alias").await;
}

#[tokio::test]
async fn m4_a4_lower() {
    m4_case("a4_lower").await;
}

#[tokio::test]
async fn m4_spawn_mask() {
    m4_case("spawn_mask").await;
}

#[tokio::test]
async fn m4_fallback_lower() {
    m4_case("fallback_lower").await;
}

#[tokio::test]
async fn m4_fallback_hide() {
    m4_case("fallback_hide").await;
}

#[tokio::test]
async fn m4_reload_child() {
    m4_case("reload_child").await;
}

#[tokio::test]
async fn m4_reload_disabled() {
    m4_case("reload_disabled").await;
}

#[tokio::test]
async fn m4_default_mask() {
    m4_case("default_mask").await;
}

#[tokio::test]
async fn m4_variant_wire() {
    m4_case("variant_wire").await;
}

#[tokio::test]
async fn m4_narrow_spawn() {
    m4_case("narrow_spawn").await;
}

#[tokio::test]
async fn rc11_subscription_migration_starts_without_pins() {
    use ref_proto::{ERR_CONFIG_CONFLICT, ERR_CONFIG_UNAVAILABLE};

    // Both spellings were in the remote bytes. A pre-v8 subscription never
    // had a saved parent Put, and migration must not synthesize one.
    let raw = "{\n  \"agent\": {\"z\": {\"can_spawn\": true, \"spawn\": false}}\n}\n";
    let reply = Arc::new(Mutex::new(MockResp::ok_json(
        raw.into(), Some(OLD_TAG), Some(OLD_DATE),
    )));
    let source = reply.clone();
    let srv = start_http_server(Arc::new(move |_| source.lock().unwrap().clone())).await;
    let dir = dunce::canonicalize(temp_dir("rc11-upgrade")).unwrap();
    let cfg = dir.join("config");
    let hub = make_hub_with_cfg_dir(&dir, &cfg);
    let conn = client(&hub);
    let _ = call(&hub, &conn, create_team(&srv.base)).await;
    let select = Request::SelectConfigFile { file: TEAM.into(), cwd: None };
    let _ = call(&hub, &conn, select).await;
    let state_path = cfg.join("subscriptions-state.json");
    let file = cfg.join(TEAM);
    let modified = file.metadata().unwrap().modified().unwrap();
    let legacy = json!({
        "last_checked_at":123, "last_updated_at":100, "etag":OLD_TAG, "last_modified":OLD_DATE,
        "content_sha256":digest(raw.as_bytes()), "last_error":"SYNTHETIC private-path"
    });
    let mut drift = legacy.clone();
    drift["content_sha256"] = json!(digest(b"{}"));
    let mut missing = legacy.clone();
    missing["schema"] = json!(1);
    let mut future = legacy.clone();
    future["schema"] = json!(42);
    // Reuse the service-created private file, but replace the entire table.
    for (bytes, expected) in [
        ("{".to_owned(), EditStatus::Damaged),
        (json!({(TEAM):drift}).to_string(), EditStatus::Drift),
        (json!({(TEAM):missing}).to_string(), EditStatus::Damaged),
        (json!({(TEAM):future}).to_string(), EditStatus::Damaged),
    ] {
        std::fs::write(&state_path, &bytes).unwrap();
        let before = disk(&cfg);
        let got = info(call(&hub, &conn, get_team()).await);
        assert_eq!(got.subscription_edits.as_ref().unwrap().status, expected);
        for req in [reset_all(&got), save(&got, raw, vec![])] {
            rejected(&hub, &conn, req, ERR_CONFIG_UNAVAILABLE, "rc11").await;
        }
        assert!(before == disk(&cfg));
    }

    let table = json!({(TEAM):legacy, "other.json":future});
    std::fs::write(&state_path, table.to_string()).unwrap();
    let migrated = info(call(&hub, &conn, get_team()).await);
    let edits = migrated.subscription_edits.as_ref().unwrap();
    assert_eq!(edits.status, EditStatus::Ready);
    assert!(edits.changes.is_empty());
    let state = team_state(&cfg);
    assert_eq!(state["record"]["base"], raw);
    assert_eq!(state["record"]["patch"], json!([]));
    assert_eq!(state["record"]["effective_sha256"], legacy["content_sha256"]);
    assert_eq!(state["content_sha256"], legacy["content_sha256"]);
    assert!(state["etag"].is_null() && state["last_modified"].is_null());
    assert!(state["last_error"].is_null());
    assert_eq!(std::fs::read(&file).unwrap(), raw.as_bytes());
    assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);
    assert_eq!(srv.hits.load(Ordering::SeqCst), 1);

    // Only a new explicit Save creates pins. A valid but unrelated release
    // must not authorize a candidate which would shadow the other one.
    let mut local = migrated.parsed.clone();
    local["mode"]["a"]["creatable"] = json!(false);
    local["private-key"] = json!(MARKER);
    let req = save(&migrated, &local.to_string(), vec![]);
    let saved = info(call(&hub, &conn, req).await);
    let changes = &saved.subscription_edits.as_ref().unwrap().changes;
    assert_eq!(changes.len(), 2);
    let unrelated = changes.iter().find(|c| c.path == ["private-key"]).unwrap();
    let ids = vec![unrelated.id.clone().unwrap()];
    let mut next = migrated.parsed;
    next["agent"]["a"]["creatable"] = json!(true);
    *reply.lock().unwrap() = MockResp::ok_json(next.to_string(), Some(NEW_TAG), Some(NEW_DATE));
    rejected(&hub, &conn, refresh(), ERR_CONFIG_CONFLICT, "rc11").await;
    let request = srv.recorded.lock().unwrap()[1].clone();
    assert!(!request.headers.contains_key("if-none-match"));
    assert!(!request.headers.contains_key("if-modified-since"));
    let held = info(call(&hub, &conn, get_team()).await);
    let edits = held.subscription_edits.as_ref().unwrap();
    assert_eq!(edits.status, EditStatus::Conflict);
    assert_eq!(edits.changes.len(), 2);
    let blocked: Vec<_> = edits.changes.iter().filter(|c| c.blocked).collect();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].path, ["mode", "a", "creatable"]);
    let before = disk(&cfg);
    for req in [
        preview(&held, &held.raw_text, vec![], items(ids.clone())),
        save(&held, &next.to_string(), ids),
    ] {
        rejected(&hub, &conn, req, ERR_CONFIG_CONFLICT, "rc11").await;
    }
    assert!(before == disk(&cfg));
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
    let rows: Value = serde_json::from_slice(&std::fs::read(state_path).unwrap()).unwrap();
    assert_eq!(rows["other.json"], future);
    srv.handle.abort();
}
