//! Remote config subscription fetching, state persistence, and silent background auto-update.

use crate::api::ApiError;
use crate::config_files::{
    ACTIVE_FILE, effective_home, require_editable, resolve_profile, with_store,
};
use crate::http::subscription_client;
use crate::hub::Hub;
use crate::subscription_patch::{self as patch, Patch, PatchError};
use crate::subscription_store::{self as store, Candidate, CommitPlan, Record, Snapshot};
use ref_config::{ProxyConfig, SubscriptionSpec};
use ref_proto::EditStatus;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub(crate) const SUBSCRIPTIONS_STATE_FILE: &str = "subscriptions-state.json";
const MAX_SUBSCRIPTION_BYTES: usize = 2 * 1024 * 1024;
const AUTO_UPDATE_TICK: Duration = Duration::from_secs(60);
const PERSISTENT_ERROR_BACKOFF: Duration = Duration::from_secs(15 * 60);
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

fn header_value(resp: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 8192)
        .map(str::to_string)
}

fn reqwest_error_kind(err: &reqwest::Error) -> (&'static str, Option<i32>) {
    let kind = if err.is_timeout() {
        "timeout"
    } else if err.is_connect() {
        "connect"
    } else if err.is_redirect() {
        "redirect"
    } else if err.is_body() {
        "body"
    } else if err.is_decode() {
        "decode"
    } else if err.is_builder() {
        "builder"
    } else {
        "request"
    };
    let mut os = None;
    let mut src = std::error::Error::source(err);
    while let Some(e) = src {
        if let Some(io_err) = e.downcast_ref::<std::io::Error>() {
            os = io_err.raw_os_error();
            break;
        }
        src = e.source();
    }
    (kind, os)
}

pub(crate) async fn fetch_subscription(
    url_str: &str,
    proxy: &ProxyConfig,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Result<FetchOutcome, String> {
    let url = Url::parse(&validate_subscription_url(url_str)?).map_err(|_| NETWORK)?;
    let client = subscription_client(&url, proxy).map_err(|_| {
        tracing::warn!("subscription fetch failed: stage=client_init");
        NETWORK
    })?;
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
    let mut resp = req.send().await.map_err(|err| {
        let (kind, os) = reqwest_error_kind(&err);
        tracing::warn!("subscription fetch failed: stage=send kind={kind} os={os:?}");
        NETWORK
    })?;
    match resp.status() {
        StatusCode::NOT_MODIFIED if conditional => return Ok(FetchOutcome::NotModified),
        StatusCode::OK => {}
        status => {
            tracing::warn!(
                "subscription fetch failed: stage=status http={}",
                status.as_u16()
            );
            return Err(format!("HTTP {}", status.as_u16()));
        }
    }
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_SUBSCRIPTION_BYTES as u64)
    {
        tracing::warn!("subscription fetch failed: stage=headers reason=too_large");
        return Err(TOO_LARGE.into());
    }
    let etag = header_value(&resp, ETAG);
    let last_modified = header_value(&resp, LAST_MODIFIED);
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        let (kind, os) = reqwest_error_kind(&err);
        tracing::warn!("subscription fetch failed: stage=body kind={kind} os={os:?}");
        NETWORK
    })? {
        if buf.len().saturating_add(chunk.len()) > MAX_SUBSCRIPTION_BYTES {
            tracing::warn!("subscription fetch failed: stage=body reason=too_large");
            return Err(TOO_LARGE.into());
        }
        buf.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || {
        let sha256 = store::sha256(&buf);
        let raw = String::from_utf8(buf).map_err(|_| {
            tracing::warn!("subscription fetch failed: stage=decode reason=invalid_utf8");
            INVALID
        })?;
        patch::parse(&raw).map_err(|_| {
            tracing::warn!("subscription fetch failed: stage=parse reason=invalid_jsonc");
            INVALID
        })?;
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
        .map_err(|err| {
            tracing::warn!(
                "subscription proxy config load failed: code={:?}",
                err.code
            );
            NETWORK.into()
        })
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
    require_editable(snap)?;
    let state = snap.state.as_ref().ok_or(PatchError::Unavailable)?;
    Ok(state.clone())
}

fn needs_check_timestamp_write(previous: Option<i64>, now: i64) -> bool {
    previous.is_none_or(|ts| now.saturating_sub(ts) >= STARTUP_MIN_AGE_MS)
}

fn finish_drifted_or_legacy_fetch(
    dir: &Path,
    snap: &Snapshot,
    fetched: Result<FetchOutcome, String>,
) -> Result<bool, ApiError> {
    let spec = snap.spec.as_ref().ok_or(PatchError::Unavailable)?;
    let now = ref_proto::now_ms();
    match fetched {
        Err(error) => {
            if let Some(mut state) = snap.state.clone() {
                let same_err = state.last_error.as_deref() == Some(error.as_str());
                if !same_err || needs_check_timestamp_write(state.last_checked_at, now) {
                    state.last_checked_at = Some(now);
                    state.last_error = Some(error.clone());
                    let _ = store::commit(
                        dir,
                        snap,
                        CommitPlan {
                            manifest: snap.manifest.clone(),
                            state: Some(state),
                            effective: snap.effective.clone(),
                        },
                    );
                }
            }
            Err(ApiError::from(error))
        }
        Ok(FetchOutcome::NotModified) => {
            if let Ok(migrated) = store::migrate(snap) {
                let mut state = snap.state.clone().unwrap_or_default();
                state.schema = 1;
                state.content_sha256 = Some(store::sha256(migrated.base.as_bytes()));
                state.record = Some(migrated);
                state.last_checked_at = Some(now);
                state.last_error = None;
                store::commit(
                    dir,
                    snap,
                    CommitPlan {
                        manifest: snap.manifest.clone(),
                        state: Some(state),
                        effective: snap.effective.clone(),
                    },
                )?;
            }
            Ok(false)
        }
        Ok(FetchOutcome::Updated(download)) => {
            // Legacy rc.11 SHA match: migrate baseline and rebase cleanly.
            if snap.status == Some(EditStatus::BaselineMissing)
                && let Ok(migrated) = store::migrate(snap)
            {
                let mut state = snap.state.clone().unwrap_or_default();
                state.schema = 1;
                state.content_sha256 = Some(store::sha256(migrated.base.as_bytes()));
                state.record = Some(migrated);
                let mut migrated_snap = snap.clone();
                migrated_snap.state = Some(state);
                migrated_snap.status = Some(EditStatus::Ready);
                return finish_fetch_with_base(dir, snap, &migrated_snap, download);
            }

            // If local file is missing or already byte-identical to remote, adopt cleanly.
            if snap.effective.is_none()
                || snap.effective.as_deref() == Some(download.raw.as_bytes())
            {
                let effective = Some(download.raw.as_bytes().to_vec());
                let changed = effective != snap.effective;
                let state = SubscriptionState::initial(&spec.url, download);
                store::commit(
                    dir,
                    snap,
                    CommitPlan {
                        manifest: snap.manifest.clone(),
                        state: Some(state),
                        effective,
                    },
                )?;
                return Ok(changed);
            }

            // Local file drifted or has no trusted baseline: never overwrite before user review.
            // Stage the downloaded remote document as a pending candidate with local edits computed
            // against the previous known base (when available) or the current local document.
            let local_bytes = snap.effective.as_deref().ok_or(PatchError::Unavailable)?;
            let local_raw = std::str::from_utf8(local_bytes).map_err(|_| PatchError::Invalid)?;
            let local_doc = patch::parse(local_raw)?;
            let next_doc = patch::parse(&download.raw)?;

            let mut state = snap.state.clone().unwrap_or_default();
            state.schema = 1;
            state.last_checked_at = Some(now);
            let (mut record, trust) = if let Some(existing) = snap.record()
                && let Ok(base_doc) = patch::parse(&existing.base)
            {
                let local_patch =
                    patch::edit(&base_doc, &base_doc, &local_doc, &existing.patch)?;
                let mut rec = existing.clone();
                rec.patch = local_patch;
                rec.effective_sha256 = store::sha256(local_bytes);
                rec.renew();
                let trust = matches!(
                    patch::rebase(&base_doc, &next_doc, &rec.patch),
                    Err(PatchError::TrustRequired)
                );
                (rec, trust)
            } else {
                let mut rec = Record::new(&spec.url, local_raw.to_owned());
                rec.effective_sha256 = store::sha256(local_bytes);
                let trust = matches!(
                    patch::rebase(&local_doc, &next_doc, &Patch::default()),
                    Err(PatchError::TrustRequired)
                );
                (rec, trust)
            };
            let blocked: Vec<String> = record
                .patch
                .0
                .iter()
                .filter_map(|op| op.id.clone())
                .collect();
            record.candidate = Some(download);
            record.blocked = blocked.clone();
            record.trust_required = trust;
            state.content_sha256 = Some(store::sha256(record.base.as_bytes()));
            state.record = Some(record);
            state.last_error = Some(if trust { TRUST } else { CONFLICT }.into());
            store::commit(
                dir,
                snap,
                CommitPlan {
                    manifest: snap.manifest.clone(),
                    state: Some(state),
                    effective: snap.effective.clone(),
                },
            )?;
            if trust {
                Err(PatchError::TrustRequired.into())
            } else {
                Err(PatchError::Conflict(blocked).into())
            }
        }
    }
}

fn finish_fetch_with_base(
    dir: &Path,
    commit_snap: &Snapshot,
    work_snap: &Snapshot,
    download: Candidate,
) -> Result<bool, ApiError> {
    let mut state = checked_state(work_snap)?;
    state.last_checked_at = Some(ref_proto::now_ms());
    let mut effective = commit_snap.effective.clone();
    let mut failure = None;
    let record = work_snap.record().ok_or(PatchError::Unavailable)?;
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
    let changed = effective != commit_snap.effective;
    store::commit(
        dir,
        commit_snap,
        CommitPlan {
            manifest: commit_snap.manifest.clone(),
            state: Some(state),
            effective,
        },
    )?;
    match failure {
        Some(err) => Err(err),
        None => Ok(changed),
    }
}

fn finish_fetch(
    dir: &Path,
    snap: &Snapshot,
    fetched: Result<FetchOutcome, String>,
) -> Result<bool, ApiError> {
    if matches!(
        snap.status,
        Some(EditStatus::Drift | EditStatus::BaselineMissing)
    ) {
        return finish_drifted_or_legacy_fetch(dir, snap, fetched);
    }
    let mut state = checked_state(snap)?;
    let now = ref_proto::now_ms();
    match fetched {
        Err(error) => {
            let same_err = state.last_error.as_deref() == Some(error.as_str());
            if !same_err || needs_check_timestamp_write(state.last_checked_at, now) {
                state.last_checked_at = Some(now);
                state.last_error = Some(error.clone());
                store::commit(
                    dir,
                    snap,
                    CommitPlan {
                        manifest: snap.manifest.clone(),
                        state: Some(state),
                        effective: snap.effective.clone(),
                    },
                )?;
            }
            Err(ApiError::from(error))
        }
        Ok(FetchOutcome::NotModified) => {
            if state.last_error.is_some()
                || needs_check_timestamp_write(state.last_checked_at, now)
            {
                state.last_checked_at = Some(now);
                state.last_error = None;
                store::commit(
                    dir,
                    snap,
                    CommitPlan {
                        manifest: snap.manifest.clone(),
                        state: Some(state),
                        effective: snap.effective.clone(),
                    },
                )?;
            }
            Ok(false)
        }
        Ok(FetchOutcome::Updated(download)) => finish_fetch_with_base(dir, snap, snap, download),
    }
}

/// Snapshot the target under `config_files_lock`, release the lock during HTTP,
/// then compare binding, spec, revision, and effective bytes before committing.
async fn refresh_with_mode<T: Send + 'static>(
    hub: &Arc<Hub>,
    spec: &SubscriptionSpec,
    proxy: &ProxyConfig,
    manual: bool,
    reply: impl FnOnce(&Arc<Hub>, &Path, bool) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let requested = spec.clone();
    let expected = with_store(hub, move |hub, dir| {
        let snap = store::snapshot(dir, effective_home(hub), &requested.file)?;
        if snap.spec.as_ref() != Some(&requested) {
            return Err(PatchError::Stale.into());
        }
        match snap.status {
            Some(EditStatus::Ready) => {}
            Some(EditStatus::Conflict | EditStatus::TrustRequired) if manual => {}
            Some(EditStatus::Drift) if manual => {}
            Some(EditStatus::BaselineMissing) if manual || store::migrate(&snap).is_ok() => {}
            _ => return Err(PatchError::Unavailable.into()),
        }
        Ok(snap)
    })
    .await?;
    let (etag, modified) = match expected.status {
        Some(EditStatus::Ready)
            if expected.record().is_some_and(|r| r.candidate.is_none()) =>
        {
            let st = expected.state.as_ref();
            (
                st.and_then(|s| s.etag.as_deref()),
                st.and_then(|s| s.last_modified.as_deref()),
            )
        }
        Some(EditStatus::BaselineMissing) if store::migrate(&expected).is_ok() => {
            let st = expected.state.as_ref();
            (
                st.and_then(|s| s.etag.as_deref()),
                st.and_then(|s| s.last_modified.as_deref()),
            )
        }
        _ => (None, None),
    };
    let fetched = fetch_subscription(&spec.url, proxy, etag, modified).await;
    with_store(hub, move |hub, dir| {
        let current = store::snapshot(dir, effective_home(hub), &expected.file)?;
        if !expected.same_target(&current) {
            return Err(PatchError::Stale.into());
        }
        let changed = finish_fetch(dir, &current, fetched)?;
        reply(hub, dir, changed)
    })
    .await
}

pub(crate) async fn refresh_with<T: Send + 'static>(
    hub: &Arc<Hub>,
    spec: &SubscriptionSpec,
    proxy: &ProxyConfig,
    reply: impl FnOnce(&Arc<Hub>, &Path, bool) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    refresh_with_mode(hub, spec, proxy, true, reply).await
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
    refresh_with_mode(hub, spec, proxy, false, |_, _, changed| Ok(changed))
        .await
        .map_err(|err| {
            if err.message.starts_with("HTTP ") && err.message.len() == 8 {
                err.message
            } else {
                err.code.unwrap_or(NETWORK).to_owned()
            }
        })
}

pub(crate) async fn refresh_active_if_subscribed(
    hub: &Arc<Hub>,
    cwd: Option<&str>,
) -> Option<String> {
    let config_dir = hub.opts.config_dir.as_deref()?;
    let active = with_store(hub, |hub, dir| {
        let home = effective_home(hub);
        let tables = store::load_tables(dir, home)?;
        if tables.manifest.subscriptions.is_empty() {
            return Ok(None);
        }
        let file = tables.manifest.active.as_deref().unwrap_or(ACTIVE_FILE);
        let snap = store::snapshot_with(dir, home, &tables, file)?;
        let eligible = match snap.status {
            Some(EditStatus::Ready) => true,
            Some(EditStatus::BaselineMissing) => store::migrate(&snap).is_ok(),
            _ => false,
        };
        if snap.effective.is_none() || !eligible {
            return Ok(None);
        }
        Ok(snap.spec)
    })
    .await;
    let spec = match active {
        Ok(spec) => spec?,
        Err(err) => {
            tracing::warn!(
                "failed to inspect active config subscription: code={:?}",
                err.code
            );
            return Some("Failed to inspect remote config subscriptions.".into());
        }
    };
    let Ok(proxy) = load_proxy_for(hub, cwd).await else {
        return Some("Failed to load subscription proxy configuration.".into());
    };
    refresh_one_subscription(hub, config_dir, &spec, &proxy)
        .await
        .err()
        .map(|error| format!("Failed to refresh remote config subscription: {error}"))
}

async fn run_auto_update_pass_inner(
    hub: &Arc<Hub>,
    is_startup: bool,
    backoff: Option<&mut HashMap<String, Instant>>,
) {
    let Some(config_dir) = hub.opts.config_dir.as_deref() else {
        return;
    };
    if hub.opts.is_mock {
        return;
    }
    let now_inst = Instant::now();
    if let Some(map) = backoff.as_deref()
        && map.get("__scan__").is_some_and(|until| *until > now_inst)
    {
        return;
    }
    let due = with_store(hub, move |hub, dir| {
        let home = effective_home(hub);
        let tables = store::load_tables(dir, home)?;
        if tables.manifest.subscriptions.is_empty() {
            return Ok(Vec::new());
        }
        let now = ref_proto::now_ms();
        let mut due = Vec::new();
        for spec in tables.manifest.subscriptions.clone() {
            let Ok(snap) = store::snapshot_with(dir, home, &tables, &spec.file) else {
                continue;
            };
            let eligible = match snap.status {
                Some(EditStatus::Ready) => true,
                Some(EditStatus::BaselineMissing) => store::migrate(&snap).is_ok(),
                _ => false,
            };
            if !eligible {
                continue;
            }
            if is_subscription_due(&spec, snap.state.as_ref(), now, is_startup) {
                due.push((snap.target.state_key, spec));
            }
        }
        Ok(due)
    })
    .await;
    let mut backoff = backoff;
    let due = match due {
        Ok(due) => {
            if let Some(map) = backoff.as_deref_mut() {
                map.remove("__scan__");
            }
            due
        }
        Err(err) => {
            tracing::warn!(
                "subscription auto-update scan failed: dir={} code={:?}",
                config_dir.display(),
                err.code
            );
            if let Some(map) = backoff.as_deref_mut() {
                map.insert("__scan__".into(), now_inst + PERSISTENT_ERROR_BACKOFF);
            }
            return;
        }
    };
    if due.is_empty() {
        return;
    }
    let proxy = match load_proxy_for(hub, None).await {
        Ok(proxy) => {
            if let Some(map) = backoff.as_deref_mut() {
                map.remove("__proxy__");
            }
            proxy
        }
        Err(reason) => {
            if let Some(map) = backoff.as_deref_mut() {
                if map.get("__proxy__").is_some_and(|until| *until > now_inst) {
                    return;
                }
                map.insert("__proxy__".into(), now_inst + PERSISTENT_ERROR_BACKOFF);
            }
            tracing::warn!(
                "subscription auto-update failed to load proxy config: reason={reason}"
            );
            return;
        }
    };
    for (key, spec) in due {
        if hub.shutdown.is_cancelled() {
            return;
        }
        if let Some(map) = backoff.as_deref()
            && map.get(&key).is_some_and(|until| *until > now_inst)
        {
            continue;
        }
        match refresh_one_subscription(hub, config_dir, &spec, &proxy).await {
            Ok(true) => {
                if let Some(map) = backoff.as_deref_mut() {
                    map.remove(&key);
                }
                tracing::info!(
                    "auto-updated remote config subscription: file={}",
                    spec.file
                );
            }
            Ok(false) => {
                if let Some(map) = backoff.as_deref_mut() {
                    map.remove(&key);
                }
            }
            Err(reason) => {
                tracing::warn!(
                    "subscription auto-update failed: file={} reason={reason}",
                    spec.file
                );
                if let Some(map) = backoff.as_deref_mut() {
                    map.insert(key, Instant::now() + PERSISTENT_ERROR_BACKOFF);
                }
            }
        }
    }
}

/// Runs one silent subscription refresh pass. Never reloads or broadcasts.
pub async fn run_auto_update_pass(hub: &Arc<Hub>, is_startup: bool) {
    run_auto_update_pass_inner(hub, is_startup, None).await;
}

/// Spawns the single background loop that silently refreshes remote config subscriptions.
/// Does nothing in mock mode.
pub fn spawn_auto_update_loop(hub: Arc<Hub>, shutdown: CancellationToken) {
    if hub.opts.is_mock {
        return;
    }
    tokio::spawn(async move {
        let mut backoff: HashMap<String, Instant> = HashMap::new();
        run_auto_update_pass_inner(&hub, true, Some(&mut backoff)).await;
        let mut ticker = tokio::time::interval(AUTO_UPDATE_TICK);
        // Consume the immediate first tick so the next regular pass runs after AUTO_UPDATE_TICK.
        ticker.tick().await;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = ticker.tick() => {
                    run_auto_update_pass_inner(&hub, false, Some(&mut backoff)).await;
                }
            }
        }
    });
}
