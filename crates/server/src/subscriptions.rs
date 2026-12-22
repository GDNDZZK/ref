//! Remote config subscription fetching, state persistence, and silent background auto-update.

use crate::config_files::{
    self, ACTIVE_FILE, effective_home, load_manifest, regular_metadata_opt, resolve_profile,
    write_cow_json,
};
use crate::http::{API_REQUEST_TIMEOUT, build_http_client};
use crate::hub::Hub;
use ref_config::{ProxyConfig, SubscriptionSpec};
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Runtime state file stored inside `hub.opts.config_dir` (`0600` atomic writes).
pub(crate) const SUBSCRIPTIONS_STATE_FILE: &str = "subscriptions-state.json";

/// Hard upper bound for a downloaded remote config payload (2 MiB).
const MAX_SUBSCRIPTION_BYTES: usize = 2 * 1024 * 1024;

const AUTO_UPDATE_TICK: Duration = Duration::from_secs(60);
const STARTUP_MIN_AGE_MS: i64 = 60 * 1000;
const ERROR_BODY_LIMIT: usize = 4096;
const MAX_ERROR_SNIPPET_CHARS: usize = 240;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SubscriptionState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_updated_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) content_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_error: Option<String>,
}

pub(crate) enum FetchOutcome {
    NotModified,
    Updated {
        bytes: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
        sha256: String,
    },
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn validate_subscription_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Subscription URL must not be empty.".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid subscription URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "Unsupported subscription URL scheme {:?}; only http and https are allowed.",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("Subscription URL must include a host.".to_string());
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_interval_minutes(interval_minutes: u32) -> Result<(), String> {
    let min = ref_proto::MIN_SUBSCRIPTION_INTERVAL_MINUTES;
    if interval_minutes < min {
        return Err(format!(
            "Subscription interval must be at least {min} minutes."
        ));
    }
    Ok(())
}

pub(crate) fn load_states(
    config_dir: &Path,
) -> Result<BTreeMap<String, SubscriptionState>, String> {
    if !config_files::verify_regular_config_dir(config_dir).map_err(|e| e.message)? {
        return Ok(BTreeMap::new());
    }
    let path = config_dir.join(SUBSCRIPTIONS_STATE_FILE);
    if regular_metadata_opt(&path, SUBSCRIPTIONS_STATE_FILE)
        .map_err(|e| e.message)?
        .is_none()
    {
        return Ok(BTreeMap::new());
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("Cannot read {SUBSCRIPTIONS_STATE_FILE}: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid {SUBSCRIPTIONS_STATE_FILE}: {e}"))
}

pub(crate) fn save_states(
    config_dir: &Path,
    states: &BTreeMap<String, SubscriptionState>,
) -> Result<(), String> {
    let path = config_dir.join(SUBSCRIPTIONS_STATE_FILE);
    let mut bytes = serde_json::to_vec_pretty(states)
        .map_err(|e| format!("Cannot serialize {SUBSCRIPTIONS_STATE_FILE}: {e}"))?;
    bytes.push(b'\n');
    write_cow_json(&path, &bytes)
}

fn header_value(resp: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

async fn read_error_snippet(resp: &mut reqwest::Response) -> String {
    let mut buf = Vec::new();
    while buf.len() < ERROR_BODY_LIMIT {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = ERROR_BODY_LIMIT - buf.len();
                let take = chunk.len().min(remaining);
                buf.extend_from_slice(&chunk[..take]);
                if take < chunk.len() {
                    break;
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    text.trim().chars().take(MAX_ERROR_SNIPPET_CHARS).collect()
}

pub(crate) async fn fetch_subscription(
    url_str: &str,
    proxy: &ProxyConfig,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Result<FetchOutcome, String> {
    let validated = validate_subscription_url(url_str)?;
    let url = Url::parse(&validated).map_err(|e| format!("Invalid subscription URL: {e}"))?;
    let client =
        build_http_client(&url, proxy, Some(API_REQUEST_TIMEOUT)).map_err(|e| format!("{e:#}"))?;
    let mut req = client.get(url);
    if let Some(tag) = etag.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(IF_NONE_MATCH, tag);
    }
    if let Some(lm) = last_modified.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(IF_MODIFIED_SINCE, lm);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| format!("request failed: {}", e.without_url()))?;
    let status = resp.status();
    if status == StatusCode::NOT_MODIFIED {
        return Ok(FetchOutcome::NotModified);
    }
    if !status.is_success() {
        let snippet = read_error_snippet(&mut resp).await;
        if snippet.is_empty() {
            return Err(format!("HTTP {status}"));
        }
        return Err(format!("HTTP {status}: {snippet}"));
    }
    if let Some(len) = resp.content_length()
        && len > MAX_SUBSCRIPTION_BYTES as u64
    {
        return Err(format!(
            "Subscription exceeds maximum size ({MAX_SUBSCRIPTION_BYTES} bytes)."
        ));
    }
    let new_etag = header_value(&resp, ETAG);
    let new_last_modified = header_value(&resp, LAST_MODIFIED);

    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed to read response body: {}", e.without_url()))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_SUBSCRIPTION_BYTES {
            return Err(format!(
                "Subscription exceeds maximum size ({MAX_SUBSCRIPTION_BYTES} bytes)."
            ));
        }
        buf.extend_from_slice(&chunk);
    }

    let text = std::str::from_utf8(&buf)
        .map_err(|_| "Subscription response is not valid UTF-8.".to_string())?;
    match ref_config::parse_jsonc(text) {
        Ok(Value::Object(_)) => {}
        Ok(_) => return Err("Subscription config must be a JSON object.".to_string()),
        Err(e) => return Err(format!("Subscription is not valid JSONC: {e}")),
    }
    let sha256 = sha256_hex(&buf);
    Ok(FetchOutcome::Updated {
        bytes: buf,
        etag: new_etag,
        last_modified: new_last_modified,
        sha256,
    })
}

fn read_existing_sha256(path: &Path, label: &str) -> Result<Option<String>, String> {
    if regular_metadata_opt(path, label)
        .map_err(|e| e.message)?
        .is_none()
    {
        return Ok(None);
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read {label}: {e}"))?;
    Ok(Some(sha256_hex(&bytes)))
}

fn is_subscription_due(
    spec: &SubscriptionSpec,
    state: Option<&SubscriptionState>,
    now_ms: i64,
    is_startup: bool,
) -> bool {
    let last_checked = state.and_then(|s| s.last_checked_at);
    if is_startup {
        let on_startup = spec.update_on_startup.unwrap_or(spec.auto_update);
        if !on_startup {
            return false;
        }
        return last_checked.is_none_or(|ts| now_ms.saturating_sub(ts) >= STARTUP_MIN_AGE_MS);
    }
    if !spec.auto_update {
        return false;
    }
    if spec.interval_minutes < ref_proto::MIN_SUBSCRIPTION_INTERVAL_MINUTES {
        tracing::warn!(
            "skipping subscription {:?}: interval_minutes ({}) is below minimum ({})",
            spec.file,
            spec.interval_minutes,
            ref_proto::MIN_SUBSCRIPTION_INTERVAL_MINUTES
        );
        return false;
    }
    let interval_ms = i64::from(spec.interval_minutes) * 60 * 1000;
    last_checked.is_none_or(|ts| now_ms.saturating_sub(ts) >= interval_ms)
}

async fn load_proxy_for(hub: &Arc<Hub>, cwd: Option<&str>) -> Result<ProxyConfig, String> {
    let hub_clone = hub.clone();
    let dir = cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| hub.opts.server_cwd.clone())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    tokio::task::spawn_blocking(move || hub_clone.load_config(&dir).proxy)
        .await
        .map_err(|e| format!("loading proxy config failed: {e}"))
}

pub(crate) fn spec_matches_key(
    config_dir: &Path,
    home: Option<&Path>,
    spec: &SubscriptionSpec,
    key: &str,
) -> bool {
    resolve_profile(config_dir, home, &spec.file)
        .ok()
        .is_some_and(|r| r.state_key == key)
}

/// Fetches a single subscription without holding `config_files_lock`, then re-verifies the
/// manifest entry under the lock before updating the cached file and state.
///
/// Returns `Ok(true)` if the cached config file on disk was updated, `Ok(false)` if unchanged
/// or concurrently unsubscribed/re-pointed, and `Err(sanitized_err)` if the fetch or write failed.
pub(crate) async fn refresh_one_subscription(
    hub: &Arc<Hub>,
    config_dir: &Path,
    spec: &SubscriptionSpec,
    proxy: &ProxyConfig,
) -> Result<bool, String> {
    let home = effective_home(hub).map(Path::to_path_buf);
    let resolved =
        resolve_profile(config_dir, home.as_deref(), &spec.file).map_err(|e| e.message)?;
    let url = validate_subscription_url(&spec.url)?;

    let (etag, last_modified) = {
        let _guard = hub.config_files_lock.lock().await;
        let dir = config_dir.to_path_buf();
        let key = resolved.state_key.clone();
        let path = resolved.path.clone();
        let label = resolved.display_file.clone();
        let is_external = resolved.is_external;
        tokio::task::spawn_blocking(
            move || -> Result<(Option<String>, Option<String>), String> {
                let states = load_states(&dir)?;
                let Some(st) = states.get(&key) else {
                    return Ok((None, None));
                };
                if st.etag.is_none() && st.last_modified.is_none() {
                    return Ok((None, None));
                }
                let Some(recorded_sha) = st.content_sha256.as_deref() else {
                    return Ok((None, None));
                };
                if !is_external {
                    config_files::verify_regular_parents(&dir, &path).map_err(|e| e.message)?;
                }
                let disk_sha = read_existing_sha256(&path, &label)?;
                if disk_sha.as_deref() != Some(recorded_sha) {
                    return Ok((None, None));
                }
                Ok((st.etag.clone(), st.last_modified.clone()))
            },
        )
        .await
        .map_err(|e| format!("reading subscription state failed: {e}"))??
    };

    let cond_etag = etag.as_deref();
    let cond_lm = last_modified.as_deref();
    let fetch_res = fetch_subscription(&url, proxy, cond_etag, cond_lm).await;

    let _guard = hub.config_files_lock.lock().await;
    let dir = config_dir.to_path_buf();
    let expected_url = url;
    let home_opt = home;
    tokio::task::spawn_blocking(move || -> Result<bool, String> {
        let manifest = load_manifest(&dir).map_err(|e| e.message)?;
        let still_matches = manifest.subscriptions.iter().any(|cur| {
            spec_matches_key(&dir, home_opt.as_deref(), cur, &resolved.state_key)
                && cur.url.trim() == expected_url
        });
        if !still_matches {
            return Ok(false);
        }

        let now = ref_proto::now_ms();
        let mut states = load_states(&dir)?;
        let entry = states.entry(resolved.state_key.clone()).or_default();
        entry.last_checked_at = Some(now);

        match fetch_res {
            Err(err) => {
                entry.last_error = Some(err.clone());
                save_states(&dir, &states)?;
                Err(err)
            }
            Ok(FetchOutcome::NotModified) => {
                entry.last_error = None;
                save_states(&dir, &states)?;
                Ok(false)
            }
            Ok(FetchOutcome::Updated {
                bytes,
                etag,
                last_modified,
                sha256,
            }) => {
                if !resolved.is_external {
                    config_files::verify_regular_parents(&dir, &resolved.path)
                        .map_err(|e| e.message)?;
                }
                let disk_sha = read_existing_sha256(&resolved.path, &resolved.display_file)?;
                let unchanged = disk_sha.as_deref() == Some(sha256.as_str());
                if !unchanged {
                    write_cow_json(&resolved.path, &bytes)?;
                    entry.last_updated_at = Some(now);
                }
                entry.etag = etag;
                entry.last_modified = last_modified;
                entry.content_sha256 = Some(sha256);
                entry.last_error = None;
                save_states(&dir, &states)?;
                Ok(!unchanged)
            }
        }
    })
    .await
    .map_err(|e| format!("updating subscription failed: {e}"))?
}

/// Refreshes the currently active profile before `ops::reload_all` if it is subscribed.
/// Returns `Some(warning)` on failure while leaving the local cached file untouched.
pub(crate) async fn refresh_active_if_subscribed(
    hub: &Arc<Hub>,
    cwd: Option<&str>,
) -> Option<String> {
    let config_dir = hub.opts.config_dir.clone()?;
    let home = effective_home(hub).map(Path::to_path_buf);

    let active_spec = {
        let _guard = hub.config_files_lock.lock().await;
        let dir = config_dir.clone();
        let home_opt = home.clone();
        let res =
            tokio::task::spawn_blocking(move || -> Result<Option<SubscriptionSpec>, String> {
                let manifest = load_manifest(&dir).map_err(|e| e.message)?;
                let active_raw = manifest.active.as_deref().unwrap_or(ACTIVE_FILE);
                let active = resolve_profile(&dir, home_opt.as_deref(), active_raw)
                    .map_err(|e| e.message)?;
                let spec = manifest
                    .subscriptions
                    .into_iter()
                    .find(|s| spec_matches_key(&dir, home_opt.as_deref(), s, &active.state_key));
                Ok(spec)
            })
            .await;
        match res {
            Ok(Ok(Some(spec))) => spec,
            Ok(Ok(None)) => return None,
            Ok(Err(err)) => {
                return Some(format!(
                    "Failed to inspect remote config subscriptions: {err}"
                ));
            }
            Err(err) => {
                return Some(format!(
                    "Failed to inspect remote config subscriptions: {err}"
                ));
            }
        }
    };

    let proxy = match load_proxy_for(hub, cwd).await {
        Ok(proxy) => proxy,
        Err(err) => {
            return Some(format!(
                "Failed to load proxy config for remote config subscription: {err}"
            ));
        }
    };
    match refresh_one_subscription(hub, &config_dir, &active_spec, &proxy).await {
        Ok(_) => None,
        Err(err) => Some(format!(
            "Failed to refresh remote config subscription ({}): {err}",
            active_spec.file
        )),
    }
}

/// Runs one silent subscription refresh pass across all due entries in `profiles.json`.
/// Never calls `ops::reload_all` or broadcasts `ConfigChanged`.
pub async fn run_auto_update_pass(hub: &Arc<Hub>, is_startup: bool) {
    let Some(config_dir) = hub.opts.config_dir.clone() else {
        return;
    };
    let home = effective_home(hub).map(Path::to_path_buf);

    let due_specs = {
        let _guard = hub.config_files_lock.lock().await;
        let dir = config_dir.clone();
        let home_opt = home.clone();
        let res = tokio::task::spawn_blocking(move || -> Result<Vec<SubscriptionSpec>, String> {
            let manifest = load_manifest(&dir).map_err(|e| e.message)?;
            if manifest.subscriptions.is_empty() {
                return Ok(Vec::new());
            }
            let states = load_states(&dir)?;
            let now = ref_proto::now_ms();
            let mut due = Vec::new();
            for spec in manifest.subscriptions {
                let Ok(resolved) = resolve_profile(&dir, home_opt.as_deref(), &spec.file) else {
                    tracing::warn!("skipping subscription with invalid path {:?}", spec.file);
                    continue;
                };
                if is_subscription_due(&spec, states.get(&resolved.state_key), now, is_startup) {
                    due.push(spec);
                }
            }
            Ok(due)
        })
        .await;
        match res {
            Ok(Ok(specs)) => specs,
            Ok(Err(err)) => {
                tracing::warn!("subscription auto-update scan failed: {err}");
                return;
            }
            Err(err) => {
                tracing::warn!("subscription auto-update scan task failed: {err}");
                return;
            }
        }
    };

    if due_specs.is_empty() {
        return;
    }

    let proxy = match load_proxy_for(hub, None).await {
        Ok(proxy) => proxy,
        Err(err) => {
            tracing::warn!("subscription auto-update failed to load proxy config: {err}");
            return;
        }
    };
    for spec in due_specs {
        if hub.shutdown.is_cancelled() {
            return;
        }
        match refresh_one_subscription(hub, &config_dir, &spec, &proxy).await {
            Ok(true) => tracing::info!("auto-updated remote config subscription {}", spec.file),
            Ok(false) => {}
            Err(err) => {
                tracing::warn!("auto-update failed for subscription {}: {err}", spec.file);
            }
        }
    }
}

/// Spawns the single background loop that silently refreshes remote config subscriptions.
/// Does nothing in mock mode.
pub fn spawn_auto_update_loop(hub: Arc<Hub>, shutdown: CancellationToken) {
    if hub.opts.is_mock {
        return;
    }
    tokio::spawn(async move {
        run_auto_update_pass(&hub, true).await;
        let mut ticker = tokio::time::interval(AUTO_UPDATE_TICK);
        // Consume the immediate first tick so the next regular pass runs after AUTO_UPDATE_TICK.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = ticker.tick() => {
                    run_auto_update_pass(&hub, false).await;
                }
            }
        }
    });
}
