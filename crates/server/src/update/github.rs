//! Static `release-meta` metadata client with global proxy support, ETag disk caching,
//! 6-hour startup cooldown, HTTP client reuse, and paginated on-demand release fetching.

use anyhow::{Context, Result, anyhow, bail};
use futures_util::future::try_join_all;
use ref_config::ProxyConfig;
use ref_proto::{ReleaseListPage, ReleaseSummary};
use reqwest::header::{ETAG, IF_NONE_MATCH};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::update::install::{PackageKind, release_has_matching_assets};
use crate::update::semver::{self, SemVer};
use crate::util::{lock, write_atomic};

pub const GITHUB_REPO: &str = "GDNDZZK/ref";
pub const DEFAULT_META_BASE: &str = "https://raw.githubusercontent.com/GDNDZZK/ref/release-meta";
/// Startup check cooldown: reuse cached check result if younger than 6 hours.
pub const CHECK_COOLDOWN_MS: i64 = 6 * 60 * 60 * 1000;
const API_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CACHE_FILE: &str = "update-check.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseIndex {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub generated_at: String,
    #[serde(default)]
    pub latest_stable: Option<String>,
    #[serde(default)]
    pub latest_all: Option<String>,
    #[serde(default)]
    pub releases: Vec<ReleaseIndexEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseIndexEntry {
    pub tag: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAsset {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: Option<String>,
}

impl GithubAsset {
    /// Returns the validated lowercase 64-hex SHA-256 checksum, if present and valid.
    pub fn normalized_sha256(&self) -> Option<String> {
        let raw = self.sha256.as_deref()?.trim();
        if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(raw.to_ascii_lowercase())
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubRelease {
    pub tag: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCheckCache {
    #[serde(default)]
    pub checked_at: Option<i64>,
    #[serde(default)]
    pub etag_index: Option<String>,
    #[serde(default)]
    pub cached_latest_stable: Option<GithubRelease>,
    #[serde(default)]
    pub cached_latest_all: Option<GithubRelease>,
    #[serde(default)]
    pub include_prerelease: bool,
    #[serde(default)]
    pub cached_index: Option<ReleaseIndex>,
}

/// Result returned by [`check_latest_release`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckLatestResult {
    pub latest: Option<GithubRelease>,
    pub index: Option<ReleaseIndex>,
    pub checked_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ClientCacheKey {
    base: String,
    proxy: ProxyConfig,
    desktop_proxy: Option<ref_sys::proxy::SystemProxy>,
}

#[derive(Debug, Default)]
struct MetaCacheInner {
    client: Option<(ClientCacheKey, reqwest::Client)>,
    #[cfg(test)]
    builds: usize,
}

/// Shared HTTP client pool for `release-meta` fetches (no in-memory metadata caching).
#[derive(Debug, Default)]
pub struct MetaCache {
    inner: Mutex<MetaCacheInner>,
}

impl MetaCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&self) {}

    fn client_for(&self, base: &str, proxy: &ProxyConfig) -> Result<reqwest::Client> {
        let url = Url::parse(base).with_context(|| format!("invalid base URL {base:?}"))?;
        let desktop_proxy = resolve_desktop_proxy(&url, proxy);
        self.client_for_resolved(base, &url, proxy, desktop_proxy)
    }

    fn client_for_resolved(
        &self,
        base: &str,
        url: &Url,
        proxy: &ProxyConfig,
        desktop_proxy: Option<ref_sys::proxy::SystemProxy>,
    ) -> Result<reqwest::Client> {
        let key = ClientCacheKey {
            base: base.to_string(),
            proxy: proxy.clone(),
            desktop_proxy,
        };
        {
            let inner = lock(&self.inner);
            if let Some((cached_key, client)) = &inner.client
                && cached_key == &key
            {
                return Ok(client.clone());
            }
        }
        let client = build_http_client_with_desktop_proxy(
            url,
            proxy,
            Some(API_REQUEST_TIMEOUT),
            key.desktop_proxy.as_ref(),
        )?;
        let mut inner = lock(&self.inner);
        if let Some((cached_key, existing)) = &inner.client
            && cached_key == &key
        {
            return Ok(existing.clone());
        }
        #[cfg(test)]
        {
            inner.builds += 1;
        }
        inner.client = Some((key, client.clone()));
        Ok(client)
    }
}

pub fn api_base_url(override_base: Option<&str>) -> String {
    if let Some(base) = override_base
        && !base.trim().is_empty()
    {
        return base.trim().trim_end_matches('/').to_string();
    }
    if let Ok(env_base) = std::env::var("REF_UPDATE_API_BASE")
        && !env_base.trim().is_empty()
    {
        return env_base.trim().trim_end_matches('/').to_string();
    }
    DEFAULT_META_BASE.to_string()
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn validate_proxy_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|e| anyhow!("invalid proxy URL: {e}"))?;
    if !matches!(
        url.scheme(),
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
    ) {
        bail!("unsupported proxy scheme {:?}", url.scheme());
    }
    if url.host_str().is_none_or(str::is_empty) {
        bail!("proxy URL must include a non-empty host");
    }
    Ok(url)
}

fn redact_proxy_url(url: &Url) -> String {
    if url.username().is_empty() && url.password().is_none() {
        return url.to_string();
    }
    let mut redacted = url.clone();
    if !url.username().is_empty() {
        let _ = redacted.set_username("***");
    }
    if url.password().is_some() {
        let _ = redacted.set_password(Some("***"));
    }
    redacted.to_string()
}

fn resolve_desktop_proxy(
    target_url: &Url,
    proxy: &ProxyConfig,
) -> Option<ref_sys::proxy::SystemProxy> {
    match proxy {
        ProxyConfig::System if !is_loopback(target_url) => ref_sys::proxy::linux_desktop_proxy(),
        _ => None,
    }
}

fn apply_system_proxy(
    mut builder: reqwest::ClientBuilder,
    sys_proxy: &ref_sys::proxy::SystemProxy,
) -> reqwest::ClientBuilder {
    let no_proxy = sys_proxy
        .no_proxy_csv()
        .as_deref()
        .and_then(reqwest::NoProxy::from_string);
    if let Some(url) = &sys_proxy.http {
        match reqwest::Proxy::http(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!(
                "update: ignoring invalid system HTTP proxy: {}",
                e.without_url()
            ),
        }
    }
    if let Some(url) = &sys_proxy.https {
        match reqwest::Proxy::https(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!(
                "update: ignoring invalid system HTTPS proxy: {}",
                e.without_url()
            ),
        }
    }
    if let Some(url) = &sys_proxy.all {
        match reqwest::Proxy::all(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!(
                "update: ignoring invalid system ALL proxy: {}",
                e.without_url()
            ),
        }
    }
    builder
}

fn build_http_client_with_desktop_proxy(
    target_url: &Url,
    proxy: &ProxyConfig,
    request_timeout: Option<Duration>,
    desktop_proxy: Option<&ref_sys::proxy::SystemProxy>,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(API_CONNECT_TIMEOUT)
        .user_agent(format!("ref/{}", ref_proto::APP_VERSION));
    if let Some(t) = request_timeout {
        builder = builder.timeout(t);
    }
    if is_loopback(target_url) {
        builder = builder.no_proxy();
    } else {
        match proxy {
            ProxyConfig::System => {
                if let Some(desktop) = desktop_proxy {
                    builder = apply_system_proxy(builder, desktop);
                }
            }
            ProxyConfig::Direct => {
                builder = builder.no_proxy();
            }
            ProxyConfig::Custom(raw) => {
                let proxy_url = validate_proxy_url(raw)?;
                let redacted = redact_proxy_url(&proxy_url);
                let req_proxy = reqwest::Proxy::all(proxy_url)
                    .map_err(|e| anyhow!("invalid proxy {redacted}: {}", e.without_url()))?;
                builder = builder.no_proxy().proxy(req_proxy);
            }
            ProxyConfig::Invalid(reason) => {
                bail!("invalid proxy configuration: {reason}");
            }
        }
    }
    builder
        .build()
        .map_err(|e| anyhow!("building HTTP client: {}", e.without_url()))
}

/// Builds a `reqwest::Client` honoring top-level `ProxyConfig` (failing closed on `Invalid`).
pub fn build_http_client(
    target_url: &Url,
    proxy: &ProxyConfig,
    request_timeout: Option<Duration>,
) -> Result<reqwest::Client> {
    let desktop_proxy = resolve_desktop_proxy(target_url, proxy);
    build_http_client_with_desktop_proxy(target_url, proxy, request_timeout, desktop_proxy.as_ref())
}

fn resolve_http_client(
    base: &str,
    proxy: &ProxyConfig,
    cache: Option<&MetaCache>,
) -> Result<reqwest::Client> {
    if let Some(c) = cache {
        return c.client_for(base, proxy);
    }
    let url = Url::parse(base).with_context(|| format!("invalid base URL {base:?}"))?;
    build_http_client(&url, proxy, Some(API_REQUEST_TIMEOUT))
}

fn cache_path(state_dir: &Path) -> PathBuf {
    state_dir.join(CACHE_FILE)
}

fn load_cache(state_dir: Option<&Path>) -> UpdateCheckCache {
    let Some(dir) = state_dir else {
        return UpdateCheckCache::default();
    };
    let path = cache_path(dir);
    let Ok(raw) = std::fs::read(&path) else {
        return UpdateCheckCache::default();
    };
    serde_json::from_slice(&raw).unwrap_or_else(|e| {
        tracing::debug!("ignoring corrupt {}: {e}", path.display());
        UpdateCheckCache::default()
    })
}

fn save_cache(state_dir: Option<&Path>, cache: &UpdateCheckCache) {
    let Some(dir) = state_dir else {
        return;
    };
    let Ok(bytes) = serde_json::to_vec_pretty(cache) else {
        return;
    };
    if let Err(e) = write_atomic(&cache_path(dir), &bytes, false) {
        tracing::debug!("cannot persist update check cache: {e}");
    }
}

fn validate_tag(raw: &str) -> Result<&str> {
    let tag = raw.trim();
    if tag.is_empty()
        || tag.contains('/')
        || tag.contains('\\')
        || tag.contains('?')
        || tag.contains('#')
        || tag.contains("..")
        || tag.chars().any(char::is_whitespace)
    {
        bail!("invalid release tag {tag:?}");
    }
    Ok(tag)
}

fn sanitize_other_tag(tag: &str) -> Result<String> {
    let safe: String = tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if matches!(safe.as_str(), "" | "." | "..") {
        bail!("invalid release tag {tag:?}");
    }
    Ok(safe)
}

/// Computes the relative path for `tag` inside the `release-meta` branch.
///
/// SemVer tags resolve to `releases/{major}/{minor}/{patch}/release.json` (stable) or
/// `releases/{major}/{minor}/{patch}/{pre}.json` (prerelease), normalizing any optional
/// leading `v`/`V`. Non-SemVer tags fall back to `releases/other/{sanitized}.json`.
fn release_path_for_tag(tag: &str) -> Result<String> {
    let tag = validate_tag(tag)?;
    if let Some(ver) = SemVer::parse(tag) {
        let path = match ver.prerelease_label() {
            Some(pre) => format!(
                "releases/{}/{}/{}/{pre}.json",
                ver.major, ver.minor, ver.patch
            ),
            None => format!(
                "releases/{}/{}/{}/release.json",
                ver.major, ver.minor, ver.patch
            ),
        };
        return Ok(path);
    }
    let safe = sanitize_other_tag(tag)?;
    Ok(format!("releases/other/{safe}.json"))
}

fn validate_meta_path(path: &str) -> Result<&str> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains("..")
        || path.contains('\\')
        || path.contains('?')
        || path.contains('#')
        || path.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        bail!("invalid release metadata path {path:?}");
    }
    Ok(path)
}

fn validate_index(index: &ReleaseIndex) -> Result<()> {
    for entry in &index.releases {
        validate_meta_path(&entry.path)?;
    }
    Ok(())
}

enum ConditionalFetch<T> {
    NotModified,
    NotFound,
    Ok { value: T, etag: Option<String> },
}

async fn fetch_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url_str: &str,
    etag: Option<&str>,
) -> Result<ConditionalFetch<T>> {
    let url = Url::parse(url_str).with_context(|| format!("invalid URL {url_str:?}"))?;
    let mut req = client.get(url);
    if let Some(tag) = etag.filter(|s| !s.is_empty()) {
        req = req.header(IF_NONE_MATCH, tag);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| anyhow!("release metadata request failed: {}", e.without_url()))?;
    let status = resp.status();
    if status == StatusCode::NOT_MODIFIED {
        return Ok(ConditionalFetch::NotModified);
    }
    if status == StatusCode::NOT_FOUND {
        return Ok(ConditionalFetch::NotFound);
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.trim().chars().take(240).collect();
        if snippet.is_empty() {
            bail!("release metadata returned HTTP {status}");
        }
        bail!("release metadata returned HTTP {status}: {snippet}");
    }
    let new_etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| anyhow!("failed to read release metadata body: {}", e.without_url()))?;
    let value = serde_json::from_slice::<T>(&bytes)
        .context("failed to decode release metadata response")?;
    Ok(ConditionalFetch::Ok {
        value,
        etag: new_etag,
    })
}

async fn fetch_release_at_path(
    client: &reqwest::Client,
    base: &str,
    path: &str,
) -> Result<Option<GithubRelease>> {
    let path = validate_meta_path(path)?;
    let url = format!("{base}/{path}");
    match fetch_json::<GithubRelease>(client, &url, None).await? {
        ConditionalFetch::Ok { value, .. } => Ok(Some(value)),
        ConditionalFetch::NotFound => Ok(None),
        ConditionalFetch::NotModified => {
            bail!("unexpected 304 Not Modified without ETag")
        }
    }
}

fn select_latest_entry(
    index: &ReleaseIndex,
    include_prerelease: bool,
) -> Option<&ReleaseIndexEntry> {
    let preferred_tag = if include_prerelease {
        index.latest_all.as_deref()
    } else {
        index.latest_stable.as_deref()
    };
    if let Some(tag) = preferred_tag
        && let Some(entry) = index.releases.iter().find(|e| e.tag == tag)
    {
        return Some(entry);
    }
    if include_prerelease {
        index.releases.first()
    } else {
        index.releases.iter().find(|e| !e.prerelease)
    }
}

fn sync_other_channel_cache(
    other: &mut Option<GithubRelease>,
    expected_tag: Option<&str>,
    release: Option<&GithubRelease>,
) {
    if release.map(|r| r.tag.as_str()) == expected_tag {
        *other = release.cloned();
    } else if other.as_ref().map(|r| r.tag.as_str()) != expected_tag {
        *other = None;
    }
}

fn update_disk_channel_caches(
    disk: &mut UpdateCheckCache,
    index: &ReleaseIndex,
    include_prerelease: bool,
    release: Option<&GithubRelease>,
) {
    if include_prerelease {
        disk.cached_latest_all = release.cloned();
        let expected_stable = select_latest_entry(index, false).map(|e| e.tag.as_str());
        sync_other_channel_cache(&mut disk.cached_latest_stable, expected_stable, release);
    } else {
        disk.cached_latest_stable = release.cloned();
        let expected_all = select_latest_entry(index, true).map(|e| e.tag.as_str());
        sync_other_channel_cache(&mut disk.cached_latest_all, expected_all, release);
    }
}

/// Checks for the latest release via `{base}/index.json`, honoring the 6-hour startup cooldown
/// and ETag cache. Returns [`CheckLatestResult`] carrying the latest release, the lightweight
/// [`ReleaseIndex`] (when available), and `checked_at`.
pub async fn check_latest_release(
    base: &str,
    proxy: &ProxyConfig,
    state_dir: Option<&Path>,
    force: bool,
    include_prerelease: bool,
    now_ms: i64,
    cache: Option<&MetaCache>,
) -> Result<CheckLatestResult> {
    let mut disk = load_cache(state_dir);

    if !force
        && let Some(ts) = disk.checked_at
        && now_ms.saturating_sub(ts) < CHECK_COOLDOWN_MS
        && disk.include_prerelease == include_prerelease
    {
        let cached = if include_prerelease {
            disk.cached_latest_all.clone()
        } else {
            disk.cached_latest_stable.clone()
        };
        if let (Some(rel), Some(index)) = (cached, disk.cached_index.clone()) {
            return Ok(CheckLatestResult {
                latest: Some(rel),
                index: Some(index),
                checked_at: ts,
            });
        }
    }

    let client = resolve_http_client(base, proxy, cache)?;
    let index_url = format!("{base}/index.json");
    let cached_for_channel = if include_prerelease {
        disk.cached_latest_all.as_ref()
    } else {
        disk.cached_latest_stable.as_ref()
    };
    let etag = if cached_for_channel.is_some() && disk.cached_index.is_some() {
        disk.etag_index.as_deref()
    } else {
        None
    };

    match fetch_json::<ReleaseIndex>(&client, &index_url, etag).await? {
        ConditionalFetch::NotModified => {
            disk.checked_at = Some(now_ms);
            disk.include_prerelease = include_prerelease;
            save_cache(state_dir, &disk);
            let cached = if include_prerelease {
                disk.cached_latest_all
            } else {
                disk.cached_latest_stable
            };
            Ok(CheckLatestResult {
                latest: cached,
                index: disk.cached_index,
                checked_at: now_ms,
            })
        }
        ConditionalFetch::NotFound => {
            disk.checked_at = Some(now_ms);
            disk.etag_index = None;
            disk.cached_latest_stable = None;
            disk.cached_latest_all = None;
            disk.cached_index = None;
            disk.include_prerelease = include_prerelease;
            save_cache(state_dir, &disk);
            Ok(CheckLatestResult {
                latest: None,
                index: None,
                checked_at: now_ms,
            })
        }
        ConditionalFetch::Ok { value: index, etag } => {
            validate_index(&index)?;
            let target_entry = select_latest_entry(&index, include_prerelease);
            let release = match target_entry {
                Some(entry) => fetch_release_at_path(&client, base, &entry.path).await?,
                None => None,
            };
            disk.etag_index = if target_entry.is_some() && release.is_none() {
                None
            } else {
                etag
            };
            disk.cached_index = Some(index.clone());
            update_disk_channel_caches(&mut disk, &index, include_prerelease, release.as_ref());
            disk.checked_at = Some(now_ms);
            disk.include_prerelease = include_prerelease;
            save_cache(state_dir, &disk);
            Ok(CheckLatestResult {
                latest: release,
                index: Some(index),
                checked_at: now_ms,
            })
        }
    }
}

/// Fetches a single release by tag via direct O(1) path lookup in `release-meta`.
/// Returns `Ok(None)` when not found.
pub async fn fetch_release_by_tag_opt(
    base: &str,
    proxy: &ProxyConfig,
    tag: &str,
    cache: Option<&MetaCache>,
) -> Result<Option<GithubRelease>> {
    let path = release_path_for_tag(tag)?;
    let client = resolve_http_client(base, proxy, cache)?;
    fetch_release_at_path(&client, base, &path).await
}

/// Fetches a single release by tag (with optional leading `v`/`V` normalization).
pub async fn fetch_release_by_tag(
    base: &str,
    proxy: &ProxyConfig,
    tag: &str,
    cache: Option<&MetaCache>,
) -> Result<GithubRelease> {
    fetch_release_by_tag_opt(base, proxy, tag, cache)
        .await?
        .ok_or_else(|| anyhow!("release {:?} not found", tag.trim()))
}

pub(crate) fn to_summary(
    r: GithubRelease,
    current_version: &str,
    target: Option<&str>,
    kind: Option<PackageKind>,
) -> ReleaseSummary {
    let name = r
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| r.tag.clone());
    let has_matching_asset = match (target, kind) {
        (Some(t), Some(k)) => release_has_matching_assets(&r.assets, k, &r.tag, t),
        _ => false,
    };
    ReleaseSummary {
        is_current: semver::same_version(&r.tag, current_version),
        tag: r.tag,
        name,
        body: r.body.unwrap_or_default(),
        published_at: r.published_at.unwrap_or_default(),
        html_url: r.html_url,
        prerelease: r.prerelease,
        has_matching_asset,
    }
}

async fn fetch_index(client: &reqwest::Client, base: &str) -> Result<Option<ReleaseIndex>> {
    let index_url = format!("{base}/index.json");
    match fetch_json::<ReleaseIndex>(client, &index_url, None).await? {
        ConditionalFetch::NotFound => Ok(None),
        ConditionalFetch::Ok { value, .. } => {
            validate_index(&value)?;
            Ok(Some(value))
        }
        ConditionalFetch::NotModified => {
            bail!("unexpected 304 Not Modified without ETag")
        }
    }
}

/// Paginated release list backed by `{base}/index.json` with concurrent on-demand fetching of
/// only the current page's release JSON files.
#[allow(clippy::too_many_arguments)]
pub async fn list_releases(
    base: &str,
    proxy: &ProxyConfig,
    page: Option<u32>,
    per_page: Option<u32>,
    include_prerelease: bool,
    current_version: &str,
    target: Option<&str>,
    kind: Option<PackageKind>,
    cache: Option<&MetaCache>,
) -> Result<ReleaseListPage> {
    let requested_page = page.unwrap_or(1).max(1);
    let per_page = per_page.unwrap_or(15).clamp(1, 30);

    let client = resolve_http_client(base, proxy, cache)?;
    let Some(index) = fetch_index(&client, base).await? else {
        return Ok(ReleaseListPage {
            releases: Vec::new(),
            page: requested_page,
            next_page: None,
            has_more: false,
            include_prerelease,
        });
    };

    let filtered: Vec<&ReleaseIndexEntry> = index
        .releases
        .iter()
        .filter(|e| include_prerelease || !e.prerelease)
        .collect();
    let total = filtered.len();
    let start_idx = ((requested_page - 1) as usize).saturating_mul(per_page as usize);
    let has_more = start_idx.saturating_add(per_page as usize) < total;
    let page_paths: Vec<String> = filtered
        .into_iter()
        .skip(start_idx)
        .take(per_page as usize)
        .map(|e| e.path.clone())
        .collect();

    let fetched = try_join_all(
        page_paths
            .iter()
            .map(|path| fetch_release_at_path(&client, base, path)),
    )
    .await?;

    let releases = fetched
        .into_iter()
        .flatten()
        .map(|r| to_summary(r, current_version, target, kind))
        .collect();

    Ok(ReleaseListPage {
        releases,
        page: requested_page,
        next_page: has_more.then_some(requested_page.saturating_add(1)),
        has_more,
        include_prerelease,
    })
}

/// Builds a lightweight [`ReleaseListPage`] catalog from a pre-fetched [`ReleaseIndex`]
/// without any additional network requests.
pub fn build_release_catalog(
    index: &ReleaseIndex,
    include_prerelease: bool,
    current_version: &str,
) -> ReleaseListPage {
    let releases = index
        .releases
        .iter()
        .filter(|entry| include_prerelease || !entry.prerelease)
        .map(|entry| {
            let html_url = format!(
                "https://github.com/{GITHUB_REPO}/releases/tag/{}",
                entry.tag
            );
            let is_current = semver::same_version(&entry.tag, current_version);
            ReleaseSummary {
                name: entry.tag.clone(),
                tag: entry.tag.clone(),
                body: String::new(),
                published_at: entry.published_at.clone().unwrap_or_default(),
                html_url,
                prerelease: entry.prerelease,
                is_current,
                has_matching_asset: false,
            }
        })
        .collect();

    ReleaseListPage {
        releases,
        page: 1,
        next_page: None,
        has_more: false,
        include_prerelease,
    }
}

fn invalidate_stale_channel_caches(disk: &mut UpdateCheckCache, index: &ReleaseIndex) {
    let expected_stable = select_latest_entry(index, false).map(|e| e.tag.as_str());
    if disk
        .cached_latest_stable
        .as_ref()
        .is_some_and(|r| Some(r.tag.as_str()) != expected_stable)
    {
        disk.cached_latest_stable = None;
    }
    let expected_all = select_latest_entry(index, true).map(|e| e.tag.as_str());
    if disk
        .cached_latest_all
        .as_ref()
        .is_some_and(|r| Some(r.tag.as_str()) != expected_all)
    {
        disk.cached_latest_all = None;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReleaseCatalogResult {
    pub(crate) page: ReleaseListPage,
    pub(crate) index: Option<ReleaseIndex>,
}

pub(crate) fn latest_tag_for_channel(
    index: &ReleaseIndex,
    include_prerelease: bool,
) -> Option<&str> {
    select_latest_entry(index, include_prerelease).map(|entry| entry.tag.as_str())
}

/// Resolves the latest [`GithubRelease`] for `include_prerelease` from a fetched [`ReleaseIndex`],
/// reusing a matching cached release in `update-check.json` before fetching `{base}/{path}`.
pub(crate) async fn resolve_latest_from_index(
    base: &str,
    proxy: &ProxyConfig,
    state_dir: Option<&Path>,
    index: &ReleaseIndex,
    include_prerelease: bool,
    now_ms: i64,
    cache: Option<&MetaCache>,
) -> Result<Option<GithubRelease>> {
    let Some(entry) = select_latest_entry(index, include_prerelease) else {
        return Ok(None);
    };

    {
        let mut disk = load_cache(state_dir);
        let cached = [
            disk.cached_latest_all.as_ref(),
            disk.cached_latest_stable.as_ref(),
        ]
        .into_iter()
        .flatten()
        .find(|r| r.tag == entry.tag)
        .cloned();

        if let Some(rel) = cached {
            let channel_slot = if include_prerelease {
                disk.cached_latest_all.as_ref()
            } else {
                disk.cached_latest_stable.as_ref()
            };
            if channel_slot.is_none_or(|r| r.tag != rel.tag)
                || disk.checked_at != Some(now_ms)
                || disk.include_prerelease != include_prerelease
            {
                update_disk_channel_caches(&mut disk, index, include_prerelease, Some(&rel));
                disk.checked_at = Some(now_ms);
                disk.include_prerelease = include_prerelease;
                save_cache(state_dir, &disk);
            }
            return Ok(Some(rel));
        }
    }

    let client = resolve_http_client(base, proxy, cache)?;
    let release = fetch_release_at_path(&client, base, &entry.path).await?;
    if let Some(ref rel) = release {
        let mut disk = load_cache(state_dir);
        update_disk_channel_caches(&mut disk, index, include_prerelease, Some(rel));
        disk.checked_at = Some(now_ms);
        disk.include_prerelease = include_prerelease;
        save_cache(state_dir, &disk);
    }

    Ok(release)
}

/// Full lightweight release catalog backed solely by `{base}/index.json` (zero per-release
/// JSON fetches), reusing `update-check.json`'s `etag_index` and `cached_index` for conditional
/// GETs when `state_dir` is provided.
pub(crate) async fn list_release_catalog(
    base: &str,
    proxy: &ProxyConfig,
    state_dir: Option<&Path>,
    include_prerelease: bool,
    current_version: &str,
    cache: Option<&MetaCache>,
) -> Result<ReleaseCatalogResult> {
    let client = resolve_http_client(base, proxy, cache)?;
    let mut disk = load_cache(state_dir);
    let index_url = format!("{base}/index.json");
    let etag = if disk.etag_index.is_some() && disk.cached_index.is_some() {
        disk.etag_index.as_deref()
    } else {
        None
    };

    let index = match fetch_json::<ReleaseIndex>(&client, &index_url, etag).await? {
        ConditionalFetch::NotModified => disk.cached_index.clone(),
        ConditionalFetch::NotFound => {
            disk.etag_index = None;
            disk.cached_index = None;
            disk.cached_latest_stable = None;
            disk.cached_latest_all = None;
            save_cache(state_dir, &disk);
            None
        }
        ConditionalFetch::Ok { value: index, etag } => {
            validate_index(&index)?;
            invalidate_stale_channel_caches(&mut disk, &index);
            disk.cached_index = Some(index.clone());
            disk.etag_index = etag;
            save_cache(state_dir, &disk);
            Some(index)
        }
    };

    let Some(index) = index else {
        return Ok(ReleaseCatalogResult {
            page: ReleaseListPage {
                releases: Vec::new(),
                page: 1,
                next_page: None,
                has_more: false,
                include_prerelease,
            },
            index: None,
        });
    };

    Ok(ReleaseCatalogResult {
        page: build_release_catalog(&index, include_prerelease, current_version),
        index: Some(index),
    })
}

/// Fetches full summary and release notes for `tag` via O(1) lookup (`fetch_release_by_tag_opt`).
pub async fn get_release_summary(
    base: &str,
    proxy: &ProxyConfig,
    tag: &str,
    current_version: &str,
    target: Option<&str>,
    kind: Option<PackageKind>,
    cache: Option<&MetaCache>,
) -> Result<ReleaseSummary> {
    let release = fetch_release_by_tag_opt(base, proxy, tag, cache)
        .await?
        .ok_or_else(|| anyhow!("release {:?} not found", tag.trim()))?;
    Ok(to_summary(release, current_version, target, kind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const SAMPLE_SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    type Handler =
        Arc<dyn Fn(&str, Option<&str>) -> (u16, Vec<(&'static str, String)>, String) + Send + Sync>;

    async fn start_mock_server(handler: Handler) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let if_none_match = req.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("if-none-match")
                            .then(|| v.trim().to_string())
                    });
                    let (status, headers, body) = handler(path, if_none_match.as_deref());
                    let reason = match status {
                        200 => "OK",
                        304 => "Not Modified",
                        404 => "Not Found",
                        _ => "Error",
                    };
                    let mut resp = format!("HTTP/1.1 {status} {reason}\r\n");
                    for (k, v) in headers {
                        resp.push_str(&format!("{k}: {v}\r\n"));
                    }
                    if status != 304 {
                        // Mirror raw.githubusercontent.com returning text/plain for JSON files.
                        resp.push_str("Content-Type: text/plain; charset=utf-8\r\n");
                        resp.push_str(&format!("Content-Length: {}\r\n", body.len()));
                    } else {
                        resp.push_str("Content-Length: 0\r\n");
                    }
                    resp.push_str("Connection: close\r\n\r\n");
                    if status != 304 {
                        resp.push_str(&body);
                    }
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), task)
    }

    fn make_release(tag: &str, prerelease: bool) -> GithubRelease {
        GithubRelease {
            tag: tag.into(),
            name: Some(tag.into()),
            body: Some(format!("Notes for {tag}")),
            published_at: Some("2026-12-13T14:32:45Z".into()),
            html_url: format!("https://github.com/{GITHUB_REPO}/releases/tag/{tag}"),
            prerelease,
            assets: vec![GithubAsset {
                name: format!("ref-all-{tag}-x86_64-unknown-linux-gnu.tar.gz"),
                url: format!("https://example.test/{tag}.tar.gz"),
                size: 1024,
                sha256: Some(SAMPLE_SHA256.into()),
            }],
        }
    }

    fn make_index(
        latest_stable: Option<&str>,
        latest_all: Option<&str>,
        releases: &[(&str, bool)],
    ) -> ReleaseIndex {
        ReleaseIndex {
            schema_version: 1,
            generated_at: "2026-12-13T16:10:00Z".into(),
            latest_stable: latest_stable.map(str::to_string),
            latest_all: latest_all.map(str::to_string),
            releases: releases
                .iter()
                .map(|&(tag, prerelease)| ReleaseIndexEntry {
                    tag: tag.into(),
                    prerelease,
                    published_at: Some("2026-12-13T14:32:45Z".into()),
                    path: release_path_for_tag(tag).unwrap(),
                })
                .collect(),
        }
    }

    fn temp_state_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ref-update-gh-{name}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn release_path_for_tag_and_path_validation() {
        assert_eq!(
            release_path_for_tag("v0.2.6").unwrap(),
            "releases/0/2/6/release.json"
        );
        assert_eq!(
            release_path_for_tag("0.2.6").unwrap(),
            "releases/0/2/6/release.json"
        );
        assert_eq!(
            release_path_for_tag("V0.2.6+build.1").unwrap(),
            "releases/0/2/6/release.json"
        );
        assert_eq!(
            release_path_for_tag("v0.2.7-rc.11").unwrap(),
            "releases/0/2/7/rc.11.json"
        );
        assert_eq!(
            release_path_for_tag("0.2.7-rc.11").unwrap(),
            "releases/0/2/7/rc.11.json"
        );
        assert_eq!(
            release_path_for_tag("legacy-2026").unwrap(),
            "releases/other/legacy-2026.json"
        );
        assert_eq!(
            release_path_for_tag("nightly:2026").unwrap(),
            "releases/other/nightly_2026.json"
        );

        for bad in [
            "",
            "   ",
            ".",
            "..",
            "../secret",
            "a/b",
            "a\\b",
            "v0.2.6?x=1",
            "v0.2.6#frag",
            "v0.2.6 bad",
        ] {
            assert!(
                release_path_for_tag(bad).is_err(),
                "should reject tag {bad:?}"
            );
        }

        assert!(validate_meta_path("releases/0/2/7/rc.11.json").is_ok());
        for bad in [
            "",
            "/releases/0/2/6/release.json",
            "releases/../secret.json",
            "releases\\0\\2\\6\\release.json",
            "releases/0/2/6/release.json?x=1",
            "releases/0/2/6/release.json#frag",
            "releases/0/2/6/release.json ",
        ] {
            assert!(
                validate_meta_path(bad).is_err(),
                "should reject path {bad:?}"
            );
        }
    }

    #[test]
    fn asset_normalized_sha256_validates_and_lowercases() {
        let make_asset = |sha: Option<&str>| GithubAsset {
            name: "a.tar.gz".into(),
            url: "https://example.test/a.tar.gz".into(),
            size: 10,
            sha256: sha.map(str::to_string),
        };
        assert_eq!(
            make_asset(Some(&SAMPLE_SHA256.to_ascii_uppercase()))
                .normalized_sha256()
                .as_deref(),
            Some(SAMPLE_SHA256)
        );
        assert_eq!(
            make_asset(Some(&format!("  {SAMPLE_SHA256}  ")))
                .normalized_sha256()
                .as_deref(),
            Some(SAMPLE_SHA256)
        );
        assert_eq!(make_asset(None).normalized_sha256(), None);
        assert_eq!(make_asset(Some("short")).normalized_sha256(), None);
        let non_hex = format!("g{}", &SAMPLE_SHA256[1..]);
        assert_eq!(make_asset(Some(&non_hex)).normalized_sha256(), None);
    }

    #[test]
    fn load_cache_tolerates_legacy_disk_format() {
        let state = temp_state_dir("legacy-cache");
        let legacy_empty = r#"{
            "checked_at": 1000,
            "etag_latest": "\"old-etag\"",
            "etag_list": "\"old-list\"",
            "cached_latest_stable": null,
            "cached_latest_all": null,
            "include_prerelease": false
        }"#;
        std::fs::write(cache_path(&state), legacy_empty).unwrap();
        let loaded = load_cache(Some(&state));
        assert_eq!(loaded.checked_at, Some(1000));
        assert_eq!(loaded.etag_index, None);

        let legacy_release = r#"{
            "checked_at": 1000,
            "cached_latest_stable": {
                "tag_name": "v0.2.6",
                "assets": []
            }
        }"#;
        std::fs::write(cache_path(&state), legacy_release).unwrap();
        let fallback = load_cache(Some(&state));
        assert_eq!(fallback.checked_at, None);
        assert!(fallback.cached_latest_stable.is_none());

        let _ = std::fs::remove_dir_all(state);
    }

    #[tokio::test]
    async fn stable_check_uses_index_etag_304_and_cooldown() {
        let index_hits = Arc::new(AtomicUsize::new(0));
        let release_hits = Arc::new(AtomicUsize::new(0));
        let index_hits_c = index_hits.clone();
        let release_hits_c = release_hits.clone();

        let index_json = serde_json::to_string(&make_index(
            Some("v0.2.7"),
            Some("v0.2.7"),
            &[("v0.2.7", false)],
        ))
        .unwrap();
        let rel_json = serde_json::to_string(&make_release("v0.2.7", false)).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, inm| {
            if path == "/index.json" {
                index_hits_c.fetch_add(1, Ordering::SeqCst);
                if inm == Some("\"etag-v027\"") {
                    return (304, vec![], String::new());
                }
                return (
                    200,
                    vec![("ETag", "\"etag-v027\"".into())],
                    index_json.clone(),
                );
            }
            if path == "/releases/0/2/7/release.json" {
                release_hits_c.fetch_add(1, Ordering::SeqCst);
                return (200, vec![], rel_json.clone());
            }
            (404, vec![], "Not Found".into())
        }))
        .await;

        let state = temp_state_dir("etag");
        let meta_cache = MetaCache::new();
        let t0 = 1_760_000_000_000i64;

        // First call hits index.json + single release JSON and stores ETag + payload + index.
        let got = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            false,
            false,
            t0,
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(got.latest.unwrap().tag, "v0.2.7");
        assert_eq!(
            got.index.as_ref().and_then(|i| i.latest_stable.as_deref()),
            Some("v0.2.7")
        );
        assert_eq!(got.checked_at, t0);
        assert_eq!(index_hits.load(Ordering::SeqCst), 1);
        assert_eq!(release_hits.load(Ordering::SeqCst), 1);
        assert!(load_cache(Some(&state)).cached_index.is_some());

        // Second non-forced call within 6h reuses disk cache (latest + index) with ZERO network hits.
        let got2 = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            false,
            false,
            t0 + 60_000,
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(got2.latest.unwrap().tag, "v0.2.7");
        assert_eq!(got2.index.as_ref().map(|i| i.releases.len()), Some(1));
        assert_eq!(got2.checked_at, t0);
        assert_eq!(index_hits.load(Ordering::SeqCst), 1);
        assert_eq!(release_hits.load(Ordering::SeqCst), 1);

        // Forced call invalidates memory cache, sends If-None-Match, gets 304,
        // reuses cached_latest + cached_index, and refreshes checked_at.
        meta_cache.invalidate();
        let t1 = t0 + 120_000;
        let got3 = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            true,
            false,
            t1,
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(got3.latest.unwrap().tag, "v0.2.7");
        assert_eq!(got3.index.as_ref().map(|i| i.releases.len()), Some(1));
        assert_eq!(got3.checked_at, t1);
        assert_eq!(index_hits.load(Ordering::SeqCst), 2);
        assert_eq!(release_hits.load(Ordering::SeqCst), 1);

        server.abort();
        let _ = std::fs::remove_dir_all(state);
    }

    #[tokio::test]
    async fn prerelease_check_selects_latest_all_and_handles_channel_switch() {
        let fetched_paths = Arc::new(Mutex::new(Vec::<String>::new()));
        let fetched_paths_c = fetched_paths.clone();

        let index_json = serde_json::to_string(&make_index(
            Some("v0.2.6"),
            Some("v0.2.7-rc.11"),
            &[
                ("v0.2.7-rc.11", true),
                ("v0.2.7-rc.10", true),
                ("v0.2.6", false),
            ],
        ))
        .unwrap();
        let rc11_json = serde_json::to_string(&make_release("v0.2.7-rc.11", true)).unwrap();
        let stable_json = serde_json::to_string(&make_release("v0.2.6", false)).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, inm| {
            lock(&fetched_paths_c).push(path.to_string());
            if path == "/index.json" {
                if inm == Some("\"etag-1\"") {
                    return (304, vec![], String::new());
                }
                return (200, vec![("ETag", "\"etag-1\"".into())], index_json.clone());
            }
            if path == "/releases/0/2/7/rc.11.json" {
                return (200, vec![], rc11_json.clone());
            }
            if path == "/releases/0/2/6/release.json" {
                return (200, vec![], stable_json.clone());
            }
            (404, vec![], "Not Found".into())
        }))
        .await;

        let state = temp_state_dir("pre-switch");
        let got_pre = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            true,
            true,
            1000,
            None,
        )
        .await
        .unwrap();
        assert_eq!(got_pre.latest.unwrap().tag, "v0.2.7-rc.11");
        assert_eq!(got_pre.index.as_ref().map(|i| i.releases.len()), Some(3));
        assert_eq!(
            *lock(&fetched_paths),
            vec!["/index.json", "/releases/0/2/7/rc.11.json"]
        );

        // Switching to stable must NOT return None via 304 when cached_latest_stable is empty.
        let got_stable = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            false,
            false,
            2000,
            None,
        )
        .await
        .unwrap();
        assert_eq!(got_stable.latest.unwrap().tag, "v0.2.6");
        assert_eq!(
            *lock(&fetched_paths),
            vec![
                "/index.json",
                "/releases/0/2/7/rc.11.json",
                "/index.json",
                "/releases/0/2/6/release.json",
            ]
        );

        server.abort();
        let _ = std::fs::remove_dir_all(state);
    }

    #[tokio::test]
    async fn list_releases_filters_paginates_and_fetches_on_demand() {
        let index_hits = Arc::new(AtomicUsize::new(0));
        let release_hits = Arc::new(AtomicUsize::new(0));
        let index_hits_c = index_hits.clone();
        let release_hits_c = release_hits.clone();

        let entries = [
            ("v0.2.8-rc.3", true),
            ("v0.2.8-rc.2", true),
            ("v0.2.8-rc.1", true),
            ("v0.2.7", false),
            ("v0.2.6", false),
        ];
        let index_json =
            serde_json::to_string(&make_index(Some("v0.2.7"), Some("v0.2.8-rc.3"), &entries))
                .unwrap();
        let release_map: HashMap<String, String> = entries
            .iter()
            .map(|&(tag, pre)| {
                (
                    format!("/{}", release_path_for_tag(tag).unwrap()),
                    serde_json::to_string(&make_release(tag, pre)).unwrap(),
                )
            })
            .collect();

        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            if path == "/index.json" {
                index_hits_c.fetch_add(1, Ordering::SeqCst);
                return (200, vec![], index_json.clone());
            }
            if let Some(body) = release_map.get(path) {
                release_hits_c.fetch_add(1, Ordering::SeqCst);
                return (200, vec![], body.clone());
            }
            (404, vec![], "Not Found".into())
        }))
        .await;

        let meta_cache = MetaCache::new();

        let p1 = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(1),
            Some(2),
            true,
            "0.2.6",
            Some("x86_64-unknown-linux-gnu"),
            Some(PackageKind::All),
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(p1.page, 1);
        assert!(p1.include_prerelease);
        assert!(p1.has_more);
        assert_eq!(p1.next_page, Some(2));
        let p1_tags: Vec<&str> = p1.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(p1_tags, vec!["v0.2.8-rc.3", "v0.2.8-rc.2"]);
        assert_eq!(index_hits.load(Ordering::SeqCst), 1);
        assert_eq!(release_hits.load(Ordering::SeqCst), 2);

        // Page 2 fetches index.json and only its 2 releases.
        let p2 = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(2),
            Some(2),
            true,
            "0.2.6",
            Some("x86_64-unknown-linux-gnu"),
            Some(PackageKind::All),
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(p2.page, 2);
        assert!(p2.has_more);
        assert_eq!(p2.next_page, Some(3));
        let p2_tags: Vec<&str> = p2.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(p2_tags, vec!["v0.2.8-rc.1", "v0.2.7"]);
        assert!(p2.releases[1].has_matching_asset);
        assert_eq!(index_hits.load(Ordering::SeqCst), 2);
        assert_eq!(release_hits.load(Ordering::SeqCst), 4);

        // Page 3 fetches the remaining 1 release.
        let p3 = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(3),
            Some(2),
            true,
            "0.2.6",
            Some("x86_64-unknown-linux-gnu"),
            Some(PackageKind::All),
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(p3.page, 3);
        assert!(!p3.has_more);
        assert_eq!(p3.next_page, None);
        assert_eq!(p3.releases.len(), 1);
        assert_eq!(p3.releases[0].tag, "v0.2.6");
        assert!(p3.releases[0].is_current);
        assert_eq!(index_hits.load(Ordering::SeqCst), 3);
        assert_eq!(release_hits.load(Ordering::SeqCst), 5);

        // Stable-only listing fetches fresh index.json and only the 2 stable releases.
        let stable = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(1),
            Some(10),
            false,
            "0.2.6",
            Some("x86_64-unknown-linux-gnu"),
            Some(PackageKind::All),
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert!(!stable.include_prerelease);
        assert!(!stable.has_more);
        assert_eq!(stable.next_page, None);
        let stable_tags: Vec<&str> = stable.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(stable_tags, vec!["v0.2.7", "v0.2.6"]);
        assert_eq!(index_hits.load(Ordering::SeqCst), 4);
        assert_eq!(release_hits.load(Ordering::SeqCst), 7);
        // Out-of-range page returns empty list.
        let p4 = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(4),
            Some(2),
            true,
            "0.2.6",
            None,
            None,
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert!(p4.releases.is_empty());
        assert!(!p4.has_more);
        assert_eq!(p4.next_page, None);

        server.abort();
    }

    #[tokio::test]
    async fn list_releases_rejects_path_traversal_in_index() {
        let bad_index = r#"{
            "schema_version": 1,
            "generated_at": "2026-12-13T16:10:00Z",
            "latest_stable": "v0.2.6",
            "latest_all": "v0.2.6",
            "releases": [
                { "tag": "v0.2.6", "prerelease": false, "path": "../secret.json" }
            ]
        }"#;
        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            if path == "/index.json" {
                (200, vec![], bad_index.to_string())
            } else {
                (404, vec![], "Not Found".into())
            }
        }))
        .await;

        let err = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(1),
            Some(10),
            true,
            "0.2.6",
            None,
            None,
            None,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("invalid release metadata path"), "{err}");

        server.abort();
    }

    #[tokio::test]
    async fn fetch_release_by_tag_uses_direct_path_and_rejects_invalid_tags() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = hits.clone();
        let v026 = serde_json::to_string(&make_release("v0.2.6", false)).unwrap();
        let plain = serde_json::to_string(&make_release("0.2.5-plain", true)).unwrap();
        let legacy = serde_json::to_string(&make_release("legacy-1", false)).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            hits_c.fetch_add(1, Ordering::SeqCst);
            if path == "/releases/0/2/6/release.json" {
                (200, vec![], v026.clone())
            } else if path == "/releases/0/2/5/plain.json" {
                (200, vec![], plain.clone())
            } else if path == "/releases/other/legacy-1.json" {
                (200, vec![], legacy.clone())
            } else {
                (404, vec![], "Not Found".into())
            }
        }))
        .await;

        let meta_cache = MetaCache::new();
        let exact = fetch_release_by_tag(&base, &ProxyConfig::Direct, "v0.2.6", Some(&meta_cache))
            .await
            .unwrap();
        assert_eq!(exact.tag, "v0.2.6");
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Leading-v variants resolve to the exact same path and fetch directly on demand.
        let without_v =
            fetch_release_by_tag(&base, &ProxyConfig::Direct, "0.2.6", Some(&meta_cache))
                .await
                .unwrap();
        assert_eq!(without_v.tag, "v0.2.6");
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        let upper_v =
            fetch_release_by_tag(&base, &ProxyConfig::Direct, "V0.2.6", Some(&meta_cache))
                .await
                .unwrap();
        assert_eq!(upper_v.tag, "v0.2.6");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let stripped_v = fetch_release_by_tag(
            &base,
            &ProxyConfig::Direct,
            "v0.2.5-plain",
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(stripped_v.tag, "0.2.5-plain");

        let non_semver =
            fetch_release_by_tag(&base, &ProxyConfig::Direct, "legacy-1", Some(&meta_cache))
                .await
                .unwrap();
        assert_eq!(non_semver.tag, "legacy-1");

        let missing_opt = fetch_release_by_tag_opt(
            &base,
            &ProxyConfig::Direct,
            "v0.2.9-missing",
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert!(missing_opt.is_none());
        assert!(
            fetch_release_by_tag(
                &base,
                &ProxyConfig::Direct,
                "v0.2.9-missing",
                Some(&meta_cache)
            )
            .await
            .is_err()
        );

        for bad in ["", "   ", "../secret", "v0.2.6?x=1", "v0.2.6 bad"] {
            let err = fetch_release_by_tag(&base, &ProxyConfig::Direct, bad, Some(&meta_cache))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("invalid release tag"), "{bad:?}: {err}");
        }

        server.abort();
    }

    #[test]
    fn update_disk_channel_caches_refreshes_matching_other_channel_copy() {
        let idx = make_index(Some("v0.2.7"), Some("v0.2.7"), &[("v0.2.7", false)]);
        let mut stale = make_release("v0.2.7", false);
        stale.body = Some("Old notes".into());
        let mut fresh = make_release("v0.2.7", false);
        fresh.body = Some("Updated notes".into());

        // Pre-release check with matching stable tag refreshes `cached_latest_stable`.
        let mut disk = UpdateCheckCache {
            cached_latest_stable: Some(stale.clone()),
            ..Default::default()
        };
        update_disk_channel_caches(&mut disk, &idx, true, Some(&fresh));
        assert_eq!(
            disk.cached_latest_stable
                .as_ref()
                .and_then(|r| r.body.as_deref()),
            Some("Updated notes")
        );

        // Stable check with matching latest_all tag refreshes `cached_latest_all`.
        let mut disk2 = UpdateCheckCache {
            cached_latest_all: Some(stale),
            ..Default::default()
        };
        update_disk_channel_caches(&mut disk2, &idx, false, Some(&fresh));
        assert_eq!(
            disk2
                .cached_latest_all
                .as_ref()
                .and_then(|r| r.body.as_deref()),
            Some("Updated notes")
        );
    }

    #[tokio::test]
    async fn list_release_catalog_fetches_only_index_and_preserves_published_at() {
        let index_hits = Arc::new(AtomicUsize::new(0));
        let release_hits = Arc::new(AtomicUsize::new(0));
        let index_hits_c = index_hits.clone();
        let release_hits_c = release_hits.clone();

        let index = ReleaseIndex {
            schema_version: 1,
            generated_at: "2026-12-14T00:00:00Z".into(),
            latest_stable: Some("v0.2.7".into()),
            latest_all: Some("v0.2.8-rc.1".into()),
            releases: vec![
                ReleaseIndexEntry {
                    tag: "v0.2.8-rc.1".into(),
                    prerelease: true,
                    published_at: Some("2026-12-14T00:00:00Z".into()),
                    path: release_path_for_tag("v0.2.8-rc.1").unwrap(),
                },
                ReleaseIndexEntry {
                    tag: "v0.2.7".into(),
                    prerelease: false,
                    published_at: Some("2026-12-10T12:00:00Z".into()),
                    path: release_path_for_tag("v0.2.7").unwrap(),
                },
                ReleaseIndexEntry {
                    tag: "v0.2.6".into(),
                    prerelease: false,
                    published_at: None,
                    path: release_path_for_tag("v0.2.6").unwrap(),
                },
            ],
        };
        let index_json = serde_json::to_string(&index).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            if path == "/index.json" {
                index_hits_c.fetch_add(1, Ordering::SeqCst);
                return (200, vec![], index_json.clone());
            }
            release_hits_c.fetch_add(1, Ordering::SeqCst);
            (404, vec![], "Not Found".into())
        }))
        .await;

        let meta_cache = MetaCache::new();
        let all = list_release_catalog(
            &base,
            &ProxyConfig::Direct,
            None,
            true,
            "0.2.7",
            Some(&meta_cache),
        )
        .await
        .unwrap()
        .page;
        assert_eq!(index_hits.load(Ordering::SeqCst), 1);
        assert_eq!(release_hits.load(Ordering::SeqCst), 0);
        assert_eq!(all.page, 1);
        assert_eq!(all.next_page, None);
        assert!(!all.has_more);
        assert!(all.include_prerelease);
        assert_eq!(all.releases.len(), 3);
        assert_eq!(all.releases[0].tag, "v0.2.8-rc.1");
        assert_eq!(all.releases[0].name, "v0.2.8-rc.1");
        assert_eq!(all.releases[0].body, "");
        assert_eq!(all.releases[0].published_at, "2026-12-14T00:00:00Z");
        assert_eq!(
            all.releases[0].html_url,
            format!("https://github.com/{GITHUB_REPO}/releases/tag/v0.2.8-rc.1")
        );
        assert!(!all.releases[0].is_current);
        assert!(!all.releases[0].has_matching_asset);
        assert!(all.releases[1].is_current);
        assert_eq!(all.releases[1].published_at, "2026-12-10T12:00:00Z");
        assert_eq!(all.releases[2].published_at, "");

        // Filtering to stable fetches index.json directly (still 0 release hits).
        let stable = list_release_catalog(
            &base,
            &ProxyConfig::Direct,
            None,
            false,
            "0.2.7",
            Some(&meta_cache),
        )
        .await
        .unwrap()
        .page;
        assert_eq!(index_hits.load(Ordering::SeqCst), 2);
        assert_eq!(release_hits.load(Ordering::SeqCst), 0);
        assert!(!stable.include_prerelease);
        assert!(!stable.has_more);
        let tags: Vec<&str> = stable.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(tags, vec!["v0.2.7", "v0.2.6"]);

        server.abort();
    }

    #[tokio::test]
    async fn get_release_summary_uses_o1_fetch_and_errors_when_missing() {
        let index_hits = Arc::new(AtomicUsize::new(0));
        let release_hits = Arc::new(AtomicUsize::new(0));
        let index_hits_c = index_hits.clone();
        let release_hits_c = release_hits.clone();
        let v027_json = serde_json::to_string(&make_release("v0.2.7", false)).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            if path == "/index.json" {
                index_hits_c.fetch_add(1, Ordering::SeqCst);
                return (404, vec![], "Not Found".into());
            }
            if path == "/releases/0/2/7/release.json" {
                release_hits_c.fetch_add(1, Ordering::SeqCst);
                return (200, vec![], v027_json.clone());
            }
            (404, vec![], "Not Found".into())
        }))
        .await;

        let meta_cache = MetaCache::new();
        let summary = get_release_summary(
            &base,
            &ProxyConfig::Direct,
            "v0.2.7",
            "0.2.7",
            Some("x86_64-unknown-linux-gnu"),
            Some(PackageKind::All),
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(index_hits.load(Ordering::SeqCst), 0);
        assert_eq!(release_hits.load(Ordering::SeqCst), 1);
        assert_eq!(summary.tag, "v0.2.7");
        assert_eq!(summary.body, "Notes for v0.2.7");
        assert_eq!(summary.published_at, "2026-12-13T14:32:45Z");
        assert!(summary.is_current);
        assert!(summary.has_matching_asset);

        // Second lookup (even without leading `v`) resolves the same path and fetches directly.
        let second = get_release_summary(
            &base,
            &ProxyConfig::Direct,
            "0.2.7",
            "0.2.6",
            Some("x86_64-unknown-linux-gnu"),
            Some(PackageKind::All),
            Some(&meta_cache),
        )
        .await
        .unwrap();
        assert_eq!(index_hits.load(Ordering::SeqCst), 0);
        assert_eq!(release_hits.load(Ordering::SeqCst), 2);
        assert_eq!(second.tag, "v0.2.7");
        assert!(!second.is_current);
        let err = get_release_summary(
            &base,
            &ProxyConfig::Direct,
            "v0.9.9",
            "0.2.7",
            None,
            None,
            Some(&meta_cache),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("not found"), "{err}");

        server.abort();
    }

    #[test]
    fn build_release_catalog_filters_and_populates_fields() {
        let index = make_index(
            Some("v0.2.7"),
            Some("v0.2.8-rc.1"),
            &[("v0.2.8-rc.1", true), ("v0.2.7", false), ("v0.2.6", false)],
        );
        let all = build_release_catalog(&index, true, "0.2.7");
        assert!(all.include_prerelease);
        assert_eq!(all.page, 1);
        assert_eq!(all.next_page, None);
        assert!(!all.has_more);
        let all_tags: Vec<&str> = all.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(all_tags, vec!["v0.2.8-rc.1", "v0.2.7", "v0.2.6"]);
        assert!(all.releases[1].is_current);
        assert!(!all.releases[0].is_current);
        assert_eq!(all.releases[0].body, "");
        assert!(!all.releases[0].has_matching_asset);

        let stable = build_release_catalog(&index, false, "0.2.7");
        assert!(!stable.include_prerelease);
        let stable_tags: Vec<&str> = stable.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(stable_tags, vec!["v0.2.7", "v0.2.6"]);
    }

    #[tokio::test]
    async fn legacy_cache_without_cached_index_bypasses_cooldown_and_etag_then_backfills() {
        let inm_headers = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let inm_headers_c = inm_headers.clone();

        let index_json = serde_json::to_string(&make_index(
            Some("v0.2.7"),
            Some("v0.2.7"),
            &[("v0.2.7", false)],
        ))
        .unwrap();
        let rel_json = serde_json::to_string(&make_release("v0.2.7", false)).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, inm| {
            if path == "/index.json" {
                lock(&inm_headers_c).push(inm.map(str::to_string));
                if inm == Some("\"etag-v027\"") {
                    return (304, vec![], String::new());
                }
                return (
                    200,
                    vec![("ETag", "\"etag-v027\"".into())],
                    index_json.clone(),
                );
            }
            if path == "/releases/0/2/7/release.json" {
                return (200, vec![], rel_json.clone());
            }
            (404, vec![], "Not Found".into())
        }))
        .await;

        let state = temp_state_dir("legacy-no-index");
        let t0 = 1_760_000_000_000i64;
        // Persist a pre-Feature-1 cache: recent checked_at, etag_index, cached_latest_stable,
        // but NO `cached_index`.
        let legacy_disk = UpdateCheckCache {
            checked_at: Some(t0),
            etag_index: Some("\"etag-v027\"".into()),
            cached_latest_stable: Some(make_release("v0.2.7", false)),
            cached_latest_all: None,
            include_prerelease: false,
            cached_index: None,
        };
        save_cache(Some(&state), &legacy_disk);

        // Must NOT hit 6h cooldown and must NOT send If-None-Match because cached_index is None.
        let res = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            false,
            false,
            t0 + 10_000,
            None,
        )
        .await
        .unwrap();
        assert_eq!(res.latest.as_ref().map(|r| r.tag.as_str()), Some("v0.2.7"));
        assert_eq!(res.index.as_ref().map(|i| i.releases.len()), Some(1));
        assert_eq!(*lock(&inm_headers), vec![None]);
        assert!(load_cache(Some(&state)).cached_index.is_some());

        // Subsequent call within 6h now hits cooldown with ZERO network requests.
        let res2 = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            false,
            false,
            t0 + 20_000,
            None,
        )
        .await
        .unwrap();
        assert_eq!(res2.latest.as_ref().map(|r| r.tag.as_str()), Some("v0.2.7"));
        assert_eq!(res2.index.as_ref().map(|i| i.releases.len()), Some(1));
        assert_eq!(lock(&inm_headers).len(), 1);

        server.abort();
        let _ = std::fs::remove_dir_all(state);
    }

    #[tokio::test]
    async fn list_release_catalog_reuses_304_and_invalidates_stale_channel_cache() {
        let index_v1 = serde_json::to_string(&make_index(
            Some("v0.2.7"),
            Some("v0.2.8-rc.1"),
            &[("v0.2.8-rc.1", true), ("v0.2.7", false)],
        ))
        .unwrap();
        let index_v2 = serde_json::to_string(&make_index(
            Some("v0.2.7"),
            Some("v0.2.9-rc.1"),
            &[
                ("v0.2.9-rc.1", true),
                ("v0.2.8-rc.1", true),
                ("v0.2.7", false),
            ],
        ))
        .unwrap();
        let rel_v027 = serde_json::to_string(&make_release("v0.2.7", false)).unwrap();
        let rel_rc1 = serde_json::to_string(&make_release("v0.2.8-rc.1", true)).unwrap();
        let rel_rc2 = serde_json::to_string(&make_release("v0.2.9-rc.1", true)).unwrap();

        let version = Arc::new(AtomicUsize::new(1));
        let index_hits = Arc::new(AtomicUsize::new(0));
        let release_hits = Arc::new(AtomicUsize::new(0));
        let version_c = version.clone();
        let index_hits_c = index_hits.clone();
        let release_hits_c = release_hits.clone();

        let (base, server) = start_mock_server(Arc::new(move |path, inm| {
            if path == "/index.json" {
                index_hits_c.fetch_add(1, Ordering::SeqCst);
                let v = version_c.load(Ordering::SeqCst);
                if v == 1 {
                    if inm == Some("\"etag-1\"") {
                        return (304, vec![], String::new());
                    }
                    return (200, vec![("ETag", "\"etag-1\"".into())], index_v1.clone());
                }
                if inm == Some("\"etag-2\"") {
                    return (304, vec![], String::new());
                }
                return (200, vec![("ETag", "\"etag-2\"".into())], index_v2.clone());
            }
            release_hits_c.fetch_add(1, Ordering::SeqCst);
            if path == "/releases/0/2/7/release.json" {
                return (200, vec![], rel_v027.clone());
            }
            if path == "/releases/0/2/8/rc.1.json" {
                return (200, vec![], rel_rc1.clone());
            }
            if path == "/releases/0/2/9/rc.1.json" {
                return (200, vec![], rel_rc2.clone());
            }
            (404, vec![], "Not Found".into())
        }))
        .await;

        let state = temp_state_dir("catalog-304-invalidate");
        // Seed both channels via check_latest_release.
        let c_pre = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            true,
            true,
            1000,
            None,
        )
        .await
        .unwrap();
        assert_eq!(c_pre.latest.unwrap().tag, "v0.2.8-rc.1");
        let c_stable = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            true,
            false,
            2000,
            None,
        )
        .await
        .unwrap();
        assert_eq!(c_stable.latest.unwrap().tag, "v0.2.7");
        assert_eq!(index_hits.load(Ordering::SeqCst), 2);
        assert_eq!(release_hits.load(Ordering::SeqCst), 2);

        // Catalog query gets 304 and reuses disk.cached_index with 0 body downloads.
        let cat1 = list_release_catalog(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            true,
            "0.2.7",
            None,
        )
        .await
        .unwrap()
        .page;
        assert_eq!(cat1.releases.len(), 2);
        assert_eq!(index_hits.load(Ordering::SeqCst), 3);
        assert_eq!(release_hits.load(Ordering::SeqCst), 2);

        // Upstream publishes v0.2.9-rc.1 (stable v0.2.7 unchanged).
        version.store(2, Ordering::SeqCst);
        let cat2 = list_release_catalog(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            true,
            "0.2.7",
            None,
        )
        .await
        .unwrap()
        .page;
        assert_eq!(cat2.releases.len(), 3);
        assert_eq!(cat2.releases[0].tag, "v0.2.9-rc.1");
        assert_eq!(release_hits.load(Ordering::SeqCst), 2);

        let disk = load_cache(Some(&state));
        assert_eq!(disk.etag_index.as_deref(), Some("\"etag-2\""));
        assert!(disk.cached_latest_all.is_none());
        assert_eq!(
            disk.cached_latest_stable.as_ref().map(|r| r.tag.as_str()),
            Some("v0.2.7")
        );

        // Next check_latest_release for prerelease must bypass stale cache and fetch v0.2.9-rc.1.
        let c_pre2 = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            false,
            true,
            3000,
            None,
        )
        .await
        .unwrap();
        assert_eq!(c_pre2.latest.unwrap().tag, "v0.2.9-rc.1");
        assert_eq!(release_hits.load(Ordering::SeqCst), 3);

        server.abort();
        let _ = std::fs::remove_dir_all(state);
    }

    #[tokio::test]
    async fn meta_cache_switches_client_when_desktop_proxy_changes() {
        let hits_a = Arc::new(AtomicUsize::new(0));
        let hits_b = Arc::new(AtomicUsize::new(0));
        let hits_a_c = hits_a.clone();
        let hits_b_c = hits_b.clone();

        let (proxy_a, server_a) = start_mock_server(Arc::new(move |_, _| {
            hits_a_c.fetch_add(1, Ordering::SeqCst);
            (200, vec![], "proxy-a".into())
        }))
        .await;
        let (proxy_b, server_b) = start_mock_server(Arc::new(move |_, _| {
            hits_b_c.fetch_add(1, Ordering::SeqCst);
            (200, vec![], "proxy-b".into())
        }))
        .await;

        let base = "http://update-meta.invalid";
        let url = Url::parse(base).unwrap();
        let meta_cache = MetaCache::new();
        let sys_a = ref_sys::proxy::SystemProxy {
            http: Some(proxy_a),
            https: None,
            all: None,
            no_proxy: vec!["localhost".into()],
        };
        let sys_b = ref_sys::proxy::SystemProxy {
            http: Some(proxy_b),
            https: None,
            all: None,
            no_proxy: Vec::new(),
        };

        let c1 = meta_cache
            .client_for_resolved(base, &url, &ProxyConfig::System, Some(sys_a.clone()))
            .unwrap();
        assert_eq!(
            c1.get(format!("{base}/ping"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "proxy-a"
        );
        assert_eq!(lock(&meta_cache.inner).builds, 1);
        assert_eq!(hits_a.load(Ordering::SeqCst), 1);
        assert_eq!(hits_b.load(Ordering::SeqCst), 0);

        // Unchanged desktop proxy reuses the cached client pool without rebuilding.
        let c2 = meta_cache
            .client_for_resolved(base, &url, &ProxyConfig::System, Some(sys_a))
            .unwrap();
        assert_eq!(
            c2.get(format!("{base}/ping"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "proxy-a"
        );
        assert_eq!(lock(&meta_cache.inner).builds, 1);
        assert_eq!(hits_a.load(Ordering::SeqCst), 2);
        assert_eq!(hits_b.load(Ordering::SeqCst), 0);

        // Updated desktop proxy invalidates the cache key and switches to the new proxy.
        let c3 = meta_cache
            .client_for_resolved(base, &url, &ProxyConfig::System, Some(sys_b))
            .unwrap();
        assert_eq!(
            c3.get(format!("{base}/ping"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "proxy-b"
        );
        assert_eq!(lock(&meta_cache.inner).builds, 2);
        assert_eq!(hits_a.load(Ordering::SeqCst), 2);
        assert_eq!(hits_b.load(Ordering::SeqCst), 1);

        // Clearing desktop proxy switches client again.
        let _c4 = meta_cache
            .client_for_resolved(base, &url, &ProxyConfig::System, None)
            .unwrap();
        assert_eq!(lock(&meta_cache.inner).builds, 3);

        server_a.abort();
        server_b.abort();
    }

    #[test]
    fn system_proxy_helper_handles_loopback_non_system_and_invalid_urls() {
        let loopback = Url::parse("http://127.0.0.1:8080").unwrap();
        let remote = Url::parse("https://example.test/release.json").unwrap();
        assert_eq!(resolve_desktop_proxy(&loopback, &ProxyConfig::System), None);
        assert_eq!(resolve_desktop_proxy(&remote, &ProxyConfig::Direct), None);
        assert_eq!(
            resolve_desktop_proxy(
                &remote,
                &ProxyConfig::Custom("http://127.0.0.1:8080".into()),
            ),
            None
        );

        let invalid_sys = ref_sys::proxy::SystemProxy {
            http: Some("://bad-http".into()),
            https: Some("not a proxy".into()),
            all: Some("://bad-all".into()),
            no_proxy: vec!["127.*".into(), "*.local".into(), "<local>".into()],
        };
        assert!(
            build_http_client_with_desktop_proxy(
                &remote,
                &ProxyConfig::System,
                Some(API_REQUEST_TIMEOUT),
                Some(&invalid_sys),
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn resolve_latest_from_index_reuses_disk_cache_before_fetching() {
        let release_hits = Arc::new(AtomicUsize::new(0));
        let release_hits_c = release_hits.clone();
        let rel_rc1 = serde_json::to_string(&make_release("v0.2.9-rc.1", true)).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            release_hits_c.fetch_add(1, Ordering::SeqCst);
            if path == "/releases/0/2/9/rc.1.json" {
                return (200, vec![], rel_rc1.clone());
            }
            (404, vec![], "Not Found".into())
        }))
        .await;

        let state = temp_state_dir("resolve-from-index");
        let v028 = make_release("v0.2.8", false);
        save_cache(
            Some(&state),
            &UpdateCheckCache {
                cached_latest_all: Some(v028.clone()),
                include_prerelease: true,
                ..Default::default()
            },
        );

        let index = make_index(
            Some("v0.2.8"),
            Some("v0.2.9-rc.1"),
            &[("v0.2.9-rc.1", true), ("v0.2.8", false)],
        );
        assert_eq!(latest_tag_for_channel(&index, false), Some("v0.2.8"));
        assert_eq!(latest_tag_for_channel(&index, true), Some("v0.2.9-rc.1"));

        // Stable channel matches `v0.2.8` in `cached_latest_all` with zero HTTP hits.
        let resolved_stable = resolve_latest_from_index(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            &index,
            false,
            5000,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(resolved_stable.tag, "v0.2.8");
        assert_eq!(release_hits.load(Ordering::SeqCst), 0);
        let disk = load_cache(Some(&state));
        assert_eq!(disk.checked_at, Some(5000));
        assert!(!disk.include_prerelease);
        assert_eq!(
            disk.cached_latest_stable.as_ref().map(|r| r.tag.as_str()),
            Some("v0.2.8")
        );

        // Prerelease channel misses cache and fetches `/releases/0/2/9/rc.1.json` once.
        let resolved_pre = resolve_latest_from_index(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            &index,
            true,
            6000,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(resolved_pre.tag, "v0.2.9-rc.1");
        assert_eq!(release_hits.load(Ordering::SeqCst), 1);
        let disk2 = load_cache(Some(&state));
        assert_eq!(disk2.checked_at, Some(6000));
        assert!(disk2.include_prerelease);
        assert_eq!(
            disk2.cached_latest_all.as_ref().map(|r| r.tag.as_str()),
            Some("v0.2.9-rc.1")
        );

        server.abort();
        let _ = std::fs::remove_dir_all(state);
    }
}
