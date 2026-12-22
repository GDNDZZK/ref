//! End-to-end tests for profiles.json external paths, remote config subscriptions,
//! conditional caching (ETag / Last-Modified / SHA-256), ReloadConfig refresh,
//! auto-unsubscribe on edit, and silent background auto-update.

mod common;

use common::*;
use ref_config::Config;
use ref_proto::{ConfigFilesInfo, ConfigSubscriptionInput, Request, ServerFrame};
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
    });

    MockHttpServer {
        base: format!("http://{addr}"),
        recorded,
        hits,
        handle,
    }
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
    opts.config_loader = Arc::new(move |cwd| {
        ref_config::load_in(
            None,
            std::slice::from_ref(&cfg_dir_loader),
            None,
            cwd,
            &|_| None,
        )
    });
    ref_server::Hub::new(opts)
}

#[tokio::test]
async fn subscription_lifecycle_headers_caching_dedup_errors_and_auto_unsubscribe() {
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

    // 3b. Deleting or modifying the local cache skips conditional headers to self-heal from 200 OK.
    std::fs::remove_file(cfg_dir.join("profiles/team.json")).unwrap();
    *mode.lock().unwrap() = "v1";
    let hits_before_heal = hits.load(Ordering::SeqCst);
    let _ = call(
        &hub,
        &conn,
        Request::RefreshConfigSubscription {
            file: "profiles/team.json".into(),
            cwd: None,
        },
    )
    .await;
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_heal + 1);
    let heal_req = recorded.lock().unwrap().last().unwrap().clone();
    assert!(!heal_req.headers.contains_key("if-none-match"));
    assert!(!heal_req.headers.contains_key("if-modified-since"));
    assert_eq!(
        std::fs::read_to_string(cfg_dir.join("profiles/team.json")).unwrap(),
        v1_body
    );

    std::fs::write(
        cfg_dir.join("profiles/team.json"),
        "{\"model\":\"p/tampered\"}\n",
    )
    .unwrap();
    let hits_before_tamper_heal = hits.load(Ordering::SeqCst);
    let _ = call(
        &hub,
        &conn,
        Request::RefreshConfigSubscription {
            file: "profiles/team.json".into(),
            cwd: None,
        },
    )
    .await;
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_tamper_heal + 1);
    let tamper_req = recorded.lock().unwrap().last().unwrap().clone();
    assert!(!tamper_req.headers.contains_key("if-none-match"));
    assert!(!tamper_req.headers.contains_key("if-modified-since"));
    assert_eq!(
        std::fs::read_to_string(cfg_dir.join("profiles/team.json")).unwrap(),
        v1_body
    );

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
        assert!(
            !err.message.contains("super-secret"),
            "leaked query in {err}"
        );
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
    assert!(last_err.contains("500"), "{last_err}");
    assert!(!last_err.contains("super-secret"), "{last_err}");

    // 5. Metadata-only SetConfigSubscription with unchanged URL does NOT issue an HTTP request.
    let hits_before = hits.load(Ordering::SeqCst);
    let updated_meta: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::SetConfigSubscription {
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
    assert!(
        warn_list
            .iter()
            .any(|w| w.contains("profiles/team.json") && w.contains("500")),
        "{warn_list:?}"
    );
    let broadcast_has_warn = conn.out.drain().into_iter().any(|f| match f {
        ServerFrame::ConfigChanged { warnings } => {
            warnings.iter().any(|w| w.contains("profiles/team.json"))
        }
        _ => false,
    });
    assert!(
        broadcast_has_warn,
        "ConfigChanged should carry subscription warning"
    );

    // 7. SaveConfigFile auto-unsubscribes, cleans state, and registers subdirectory file in profiles.json.files.
    let edited = "{\"$name\":\"Edited Local\",\"model\":\"p/local\"}\n".to_string();
    let saved: ConfigFilesInfo = serde_json::from_value(
        call(
            &hub,
            &conn,
            Request::SaveConfigFile {
                file: "profiles/team.json".into(),
                content: edited.clone(),
                cwd: None,
            },
        )
        .await,
    )
    .unwrap();
    let edited_entry = saved
        .files
        .iter()
        .find(|f| f.file == "profiles/team.json")
        .expect("subdir profile must stay visible after auto-unsubscribe");
    assert!(edited_entry.subscription.is_none());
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
