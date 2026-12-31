//! Remote config subscription fetching, state persistence, and silent background auto-update.

use crate::api::ApiError;
use crate::config_files::{
    ACTIVE_FILE, Access, effective_home, load_manifest, resolve_profile, with_store,
};
use crate::http::subscription_client;
use crate::hub::Hub;
use crate::subscription_patch::{self as patch, PatchError};
use crate::subscription_store::{
    self as store, Candidate, CommitPlan, Record, Snapshot, StoreGuard,
};
use ref_config::{ProxyConfig, SubscriptionSpec};
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(crate) const SUBSCRIPTIONS_STATE_FILE: &str = "subscriptions-state.json";
const MAX_SUBSCRIPTION_BYTES: usize = 2 * 1024 * 1024;
const AUTO_UPDATE_TICK: Duration = Duration::from_secs(60);
const STARTUP_MIN_AGE_MS: i64 = 60 * 1000;
const TOO_LARGE: &str = "Subscription exceeds maximum size.";
const INVALID: &str = "Invalid subscription document.";
const NETWORK: &str = "Subscription request failed.";
const CONFLICT: &str = "Subscription changes conflict with local edits.";
const TRUST: &str = "Subscription destination requires review.";

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubscriptionState {
    #[serde(default)]
    pub(crate) schema: u32,
    #[serde(default)]
    pub(crate) fetch_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) record: Option<Record>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_updated_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_modified: Option<String>,
    /// Digest of the last accepted download, not the materialized profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) content_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) last_error: Option<String>,
}

impl std::fmt::Debug for SubscriptionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubscriptionState { .. }")
    }
}

impl SubscriptionState {
    // Pre-v8 errors could include arbitrary response bodies. Never echo free text.
    pub(crate) fn safe_error(&self) -> Option<String> {
        let error = self.last_error.as_deref()?;
        let status = error
            .strip_prefix("HTTP ")
            .is_some_and(|code| code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()));
        if status || matches!(error, TOO_LARGE | INVALID | NETWORK | CONFLICT | TRUST) {
            Some(error.into())
        } else {
            Some(NETWORK.into())
        }
    }

    pub(crate) fn initial(url: &str, download: Candidate) -> Self {
        let now = ref_proto::now_ms();
        Self {
            schema: 1,
            record: Some(Record::new(url, download.raw)),
            last_checked_at: Some(now),
            last_updated_at: Some(now),
            etag: download.etag,
            last_modified: download.last_modified,
            content_sha256: Some(download.sha256),
            ..Self::default()
        }
    }

    /// Also used when a save resolves a conflict against the pending candidate.
    pub(crate) fn accept(&mut self, download: Candidate) -> Result<(), ApiError> {
        let record = self.record.as_mut().ok_or(PatchError::Unavailable)?;
        if record.base != download.raw {
            self.last_updated_at = Some(ref_proto::now_ms());
        }
        record.base = download.raw;
        record.candidate = None;
        record.blocked.clear();
        record.trust_required = false;
        self.etag = download.etag;
        self.last_modified = download.last_modified;
        self.content_sha256 = Some(download.sha256);
        self.last_error = None;
        Ok(())
    }
}

pub(crate) enum FetchOutcome {
    NotModified,
    Updated(Candidate),
}

pub fn validate_subscription_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|_| "Invalid subscription URL.")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return Err("Subscription URL must be HTTP or HTTPS with a host.".into());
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
    store::read_states(config_dir).map_err(|_| "Subscription state unavailable.".into())
}

fn header_value(resp: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 8192)
        .map(str::to_string)
}

pub(crate) async fn fetch_subscription(
    url_str: &str,
    proxy: &ProxyConfig,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Result<FetchOutcome, String> {
    let url = Url::parse(&validate_subscription_url(url_str)?).map_err(|_| NETWORK)?;
    let client = subscription_client(&url, proxy).map_err(|_| NETWORK)?;
    let mut req = client.get(url);
    let mut conditional = false;
    if let Some(tag) = etag.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(IF_NONE_MATCH, tag);
        conditional = true;
    }
    if let Some(lm) = last_modified.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(IF_MODIFIED_SINCE, lm);
        conditional = true;
    }
    let mut resp = req.send().await.map_err(|_| NETWORK)?;
    match resp.status() {
        StatusCode::NOT_MODIFIED if conditional => return Ok(FetchOutcome::NotModified),
        StatusCode::OK => {}
        status => return Err(format!("HTTP {}", status.as_u16())),
    }
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_SUBSCRIPTION_BYTES as u64)
    {
        return Err(TOO_LARGE.into());
    }
    let etag = header_value(&resp, ETAG);
    let last_modified = header_value(&resp, LAST_MODIFIED);
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| NETWORK)? {
        if buf.len().saturating_add(chunk.len()) > MAX_SUBSCRIPTION_BYTES {
            return Err(TOO_LARGE.into());
        }
        buf.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || {
        let sha256 = store::sha256(&buf);
        let raw = String::from_utf8(buf).map_err(|_| INVALID)?;
        patch::parse(&raw).map_err(|_| INVALID)?;
        Ok(FetchOutcome::Updated(Candidate {
            raw,
            etag,
            last_modified,
            sha256,
        }))
    })
    .await
    .map_err(|_| NETWORK)?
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
    if !spec.auto_update || spec.interval_minutes < ref_proto::MIN_SUBSCRIPTION_INTERVAL_MINUTES {
        return false;
    }
    let interval_ms = i64::from(spec.interval_minutes) * 60 * 1000;
    last_checked.is_none_or(|ts| now_ms.saturating_sub(ts) >= interval_ms)
}

async fn load_proxy_for(hub: &Arc<Hub>, cwd: Option<&str>) -> Result<ProxyConfig, String> {
    let dir = cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| hub.opts.server_cwd.clone())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    crate::ops::load_config_checked(hub, dir)
        .await
        .map(|cfg| cfg.proxy)
        .map_err(|_| NETWORK.into())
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

fn checked_state(snap: &Snapshot) -> Result<SubscriptionState, ApiError> {
    crate::config_files::require_editable(snap)?;
    let record = snap.record().ok_or(PatchError::Unavailable)?;
    let state = snap.state.as_ref().ok_or(PatchError::Unavailable)?;
    let effective = snap.effective.as_deref().ok_or(PatchError::Unavailable)?;
    if state.content_sha256.as_ref() != Some(&store::sha256(record.base.as_bytes()))
        || record.effective_sha256 != store::sha256(effective)
    {
        return Err(PatchError::Unavailable.into());
    }
    Ok(state.clone())
}

fn finish_fetch(
    guard: &StoreGuard,
    snap: &Snapshot,
    fetched: Result<FetchOutcome, String>,
) -> Result<bool, ApiError> {
    let mut state = checked_state(snap)?;
    state.last_checked_at = Some(ref_proto::now_ms());
    let mut effective = snap.effective.clone();
    let mut failure = None;
    match fetched {
        Err(error) => {
            state.last_error = Some(error.clone());
            failure = Some(ApiError::from(error));
        }
        Ok(FetchOutcome::NotModified) => state.last_error = None,
        Ok(FetchOutcome::Updated(download)) => {
            let record = snap.record().ok_or(PatchError::Unavailable)?;
            let base = patch::parse(&record.base)?;
            let next = patch::parse(&download.raw)?;
            match patch::rebase(&base, &next, &record.patch) {
                Ok(doc) => {
                    let renew = record.base != download.raw || record.candidate.is_some();
                    state.accept(download)?;
                    let saved = state.record.as_mut().ok_or(PatchError::Unavailable)?;
                    saved.effective_sha256 = store::sha256(doc.raw.as_bytes());
                    if renew {
                        saved.renew();
                    }
                    effective = Some(doc.raw.into_bytes());
                }
                Err(error) => {
                    // A valid document which cannot be applied is only a reset candidate.
                    // Never replace the known-good validators, B, P or E on this path.
                    let saved = state.record.as_mut().ok_or(PatchError::Unavailable)?;
                    let trust = matches!(error, PatchError::TrustRequired);
                    let blocked = match error {
                        PatchError::Conflict(ids) => ids,
                        _ => Vec::new(),
                    };
                    let renew = saved
                        .candidate
                        .as_ref()
                        .is_none_or(|c| c.raw != download.raw)
                        || saved.blocked != blocked
                        || saved.trust_required != trust;
                    saved.candidate = Some(download);
                    saved.blocked = blocked;
                    saved.trust_required = trust;
                    if renew {
                        saved.renew();
                    }
                    state.last_error = Some(if trust { TRUST } else { CONFLICT }.into());
                    failure = Some(if trust {
                        PatchError::TrustRequired.into()
                    } else {
                        PatchError::Conflict(saved.blocked.clone()).into()
                    });
                }
            }
        }
    }
    let changed = effective != snap.effective;
    store::commit(
        guard,
        snap,
        CommitPlan {
            manifest: snap.manifest.clone(),
            state: Some(state),
            effective,
        },
    )?;
    match failure {
        Some(err) => Err(err),
        None => Ok(changed),
    }
}

/// Reserve a monotonically increasing fetch sequence under both locks, release
/// them during HTTP, and compare the binding, revision, sequence and file again
/// even on errors. Manual refresh builds its reply before releasing the lock.
pub(crate) async fn refresh_with<T: Send + 'static>(
    hub: &Arc<Hub>,
    spec: &SubscriptionSpec,
    proxy: &ProxyConfig,
    reply: impl FnOnce(&Arc<Hub>, &Path, &StoreGuard, bool) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let requested = spec.clone();
    let expected = with_store(hub, Access::Write, move |hub, _, guard| {
        let mut snap = store::snapshot(guard, effective_home(hub), &requested.file)?;
        if snap.spec.as_ref() != Some(&requested) {
            return Err(PatchError::Stale.into());
        }
        let mut state = checked_state(&snap)?;
        state.fetch_seq = state.fetch_seq.checked_add(1).ok_or(PatchError::Limit)?;
        store::commit(
            guard,
            &snap,
            CommitPlan {
                manifest: snap.manifest.clone(),
                state: Some(state.clone()),
                effective: snap.effective.clone(),
            },
        )?;
        snap.state = Some(state);
        Ok(snap)
    })
    .await?;
    let state = expected.state.as_ref().ok_or(PatchError::Unavailable)?;
    let (etag, modified) = if expected.record().is_some_and(|r| r.candidate.is_none()) {
        (state.etag.as_deref(), state.last_modified.as_deref())
    } else {
        (None, None)
    };
    let fetched = fetch_subscription(&spec.url, proxy, etag, modified).await;
    with_store(hub, Access::Write, move |hub, dir, guard| {
        let current = store::snapshot(guard, effective_home(hub), &expected.file)?;
        if !expected.same_target(&current) {
            return Err(PatchError::Stale.into());
        }
        let changed = finish_fetch(guard, &current, fetched)?;
        reply(hub, dir, guard, changed)
    })
    .await
}

pub(crate) async fn refresh_one_subscription(
    hub: &Arc<Hub>,
    config_dir: &Path,
    spec: &SubscriptionSpec,
    proxy: &ProxyConfig,
) -> Result<bool, String> {
    if hub.opts.config_dir.as_deref() != Some(config_dir) {
        return Err(NETWORK.into());
    }
    refresh_with(hub, spec, proxy, |_, _, _, changed| Ok(changed))
        .await
        .map_err(|err| {
            if err.message.starts_with("HTTP ") && err.message.len() == 8 {
                err.message
            } else {
                err.code.unwrap_or(NETWORK).to_owned()
            }
        })
}

// Refresh needs an existing E. Compare checked files, not display/state keys;
// the store still rejects ambiguous bindings when taking the snapshot.
#[cfg(unix)]
fn refresh_identity(path: &Path) -> Result<(u64, u64), ApiError> {
    use std::os::unix::fs::MetadataExt;
    store::check_path(path)?;
    let meta = std::fs::symlink_metadata(path).map_err(|_| PatchError::Unavailable)?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn refresh_identity(path: &Path) -> Result<PathBuf, ApiError> {
    store::check_path(path)?;
    dunce::canonicalize(path).map_err(|_| PatchError::Unavailable.into())
}

pub(crate) async fn refresh_active_if_subscribed(
    hub: &Arc<Hub>,
    cwd: Option<&str>,
) -> Option<String> {
    let config_dir = hub.opts.config_dir.as_deref()?;
    let active = with_store(hub, Access::Read, |hub, dir, guard| {
        let manifest = load_manifest(dir)?;
        if manifest.subscriptions.is_empty() {
            return Ok(None);
        }
        let file = manifest.active.as_deref().unwrap_or(ACTIVE_FILE);
        let home = effective_home(hub);
        let target = resolve_profile(dir, home, file)?;
        store::check_path(&target.path)?;
        if !target
            .path
            .try_exists()
            .map_err(|_| PatchError::Unavailable)?
        {
            return Ok(None);
        }
        let active = refresh_identity(&target.path)?;
        for spec in &manifest.subscriptions {
            let Ok(other) = resolve_profile(dir, home, &spec.file) else {
                continue;
            };
            if refresh_identity(&other.path).is_ok_and(|id| id == active) {
                let snap = store::snapshot(guard, home, &spec.file)?;
                if snap.manifest != manifest || snap.spec.as_ref() != Some(spec) {
                    return Err(PatchError::Stale.into());
                }
                return Ok(snap.spec);
            }
        }
        Ok(None)
    })
    .await;
    let spec = match active {
        Ok(spec) => spec?,
        Err(_) => return Some("Failed to inspect remote config subscriptions.".into()),
    };
    let Ok(proxy) = load_proxy_for(hub, cwd).await else {
        return Some("Failed to load subscription proxy configuration.".into());
    };
    refresh_one_subscription(hub, config_dir, &spec, &proxy)
        .await
        .err()
        .map(|error| format!("Failed to refresh remote config subscription: {error}"))
}

/// Runs one silent subscription refresh pass. Never reloads or broadcasts.
pub async fn run_auto_update_pass(hub: &Arc<Hub>, is_startup: bool) {
    let Some(config_dir) = hub.opts.config_dir.as_deref() else {
        return;
    };
    if hub.opts.is_mock {
        return;
    }
    let due = with_store(hub, Access::Read, move |hub, dir, _| {
        let manifest = load_manifest(dir)?;
        if manifest.subscriptions.is_empty() {
            return Ok(Vec::new());
        }
        let states = load_states(dir)?;
        let now = ref_proto::now_ms();
        let mut due = Vec::new();
        for spec in manifest.subscriptions {
            let Ok(resolved) = resolve_profile(dir, effective_home(hub), &spec.file) else {
                continue;
            };
            if is_subscription_due(&spec, states.get(&resolved.state_key), now, is_startup) {
                due.push(spec);
            }
        }
        Ok(due)
    })
    .await;
    let Ok(due) = due else {
        tracing::warn!("subscription auto-update scan failed");
        return;
    };
    if due.is_empty() {
        return;
    }
    let Ok(proxy) = load_proxy_for(hub, None).await else {
        tracing::warn!("subscription auto-update failed to load proxy config");
        return;
    };
    for spec in due {
        if hub.shutdown.is_cancelled() {
            return;
        }
        match refresh_one_subscription(hub, config_dir, &spec, &proxy).await {
            Ok(true) => tracing::info!("auto-updated remote config subscription"),
            Ok(false) => {}
            Err(_) => tracing::warn!("subscription auto-update failed"),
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
