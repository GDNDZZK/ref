//! GitHub Releases API client with global proxy support, ETag caching,
//! 6-hour startup cooldown, prerelease merging, and SemVer-sorted release listing.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use ref_config::ProxyConfig;
use ref_proto::{ReleaseListPage, ReleaseSummary};
use reqwest::header::{ACCEPT, ETAG, IF_NONE_MATCH, LINK};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};

use crate::update::install::{PackageKind, release_has_matching_assets};
use crate::update::semver::{self, SemVer};
use crate::util::write_atomic;

pub const GITHUB_REPO: &str = "GDNDZZK/ref";
pub const DEFAULT_API_BASE: &str = "https://api.github.com";
/// Startup check cooldown: reuse cached check result if younger than 6 hours.
pub const CHECK_COOLDOWN_MS: i64 = 6 * 60 * 60 * 1000;
/// Maximum GitHub pages scanned when building the sorted release catalog (5 * 100 = 500).
const MAX_CATALOG_PAGES: u32 = 5;
const GITHUB_CATALOG_PER_PAGE: u32 = 100;
const PRERELEASE_CHECK_PER_PAGE: u32 = 30;
const API_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CACHE_FILE: &str = "update-check.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub draft: bool,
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
    pub etag_latest: Option<String>,
    #[serde(default)]
    pub etag_list: Option<String>,
    #[serde(default)]
    pub cached_latest_stable: Option<GithubRelease>,
    #[serde(default)]
    pub cached_latest_all: Option<GithubRelease>,
    #[serde(default)]
    pub include_prerelease: bool,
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
    DEFAULT_API_BASE.to_string()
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

/// Builds a `reqwest::Client` honoring top-level `ProxyConfig` (failing closed on `Invalid`).
pub fn build_http_client(
    target_url: &Url,
    proxy: &ProxyConfig,
    request_timeout: Option<Duration>,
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
            ProxyConfig::System => {}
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

enum ConditionalFetch<T> {
    NotModified,
    NotFound,
    Ok {
        value: T,
        etag: Option<String>,
        link_has_next: bool,
    },
}

fn link_header_has_next(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get(LINK)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.split(',').any(|part| part.contains("rel=\"next\"")))
}

async fn fetch_json<T: serde::de::DeserializeOwned>(
    url_str: &str,
    proxy: &ProxyConfig,
    etag: Option<&str>,
) -> Result<ConditionalFetch<T>> {
    let url = Url::parse(url_str).with_context(|| format!("invalid URL {url_str:?}"))?;
    let client = build_http_client(&url, proxy, Some(API_REQUEST_TIMEOUT))?;
    let mut req = client
        .get(url)
        .header(ACCEPT, "application/vnd.github+json");
    if let Some(tag) = etag.filter(|s| !s.is_empty()) {
        req = req.header(IF_NONE_MATCH, tag);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| anyhow!("GitHub request failed: {}", e.without_url()))?;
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
            bail!("GitHub API returned HTTP {status}");
        }
        bail!("GitHub API returned HTTP {status}: {snippet}");
    }
    let new_etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let link_has_next = link_header_has_next(resp.headers());
    let value = resp
        .json::<T>()
        .await
        .context("failed to decode GitHub API response")?;
    Ok(ConditionalFetch::Ok {
        value,
        etag: new_etag,
        link_has_next,
    })
}

/// Selects the highest SemVer non-draft release from `candidates`.
pub fn pick_highest_release(candidates: Vec<GithubRelease>) -> Option<GithubRelease> {
    let mut best: Option<(Option<SemVer>, GithubRelease)> = None;
    for rel in candidates {
        if rel.draft {
            continue;
        }
        let ver = SemVer::parse(&rel.tag_name);
        let replace = match (&best, &ver) {
            (None, _) => true,
            (Some((Some(cur_v), _)), Some(cand_v)) => cand_v > cur_v,
            (Some((None, _)), Some(_)) => true,
            (Some(_), None) => false,
        };
        if replace {
            best = Some((ver, rel));
        }
    }
    best.map(|(_, rel)| rel)
}

/// Checks for the latest release, honoring the 6-hour startup cooldown and ETag cache.
/// Returns `(latest_release, checked_at_ms)`.
pub async fn check_latest_release(
    api_base: &str,
    proxy: &ProxyConfig,
    state_dir: Option<&Path>,
    force: bool,
    include_prerelease: bool,
    now_ms: i64,
) -> Result<(Option<GithubRelease>, i64)> {
    let mut cache = load_cache(state_dir);

    if !force
        && let Some(ts) = cache.checked_at
        && now_ms.saturating_sub(ts) < CHECK_COOLDOWN_MS
        && cache.include_prerelease == include_prerelease
    {
        if !include_prerelease && let Some(rel) = cache.cached_latest_stable.clone() {
            return Ok((Some(rel), ts));
        }
        if include_prerelease && let Some(rel) = cache.cached_latest_all.clone() {
            return Ok((Some(rel), ts));
        }
    }

    let latest_url = format!("{api_base}/repos/{GITHUB_REPO}/releases/latest");

    if !include_prerelease {
        let etag = cache
            .cached_latest_stable
            .as_ref()
            .and(cache.etag_latest.as_deref());
        match fetch_json::<GithubRelease>(&latest_url, proxy, etag).await? {
            ConditionalFetch::NotModified => {
                cache.checked_at = Some(now_ms);
                cache.include_prerelease = false;
                save_cache(state_dir, &cache);
                return Ok((cache.cached_latest_stable, now_ms));
            }
            ConditionalFetch::NotFound => {
                cache.checked_at = Some(now_ms);
                cache.etag_latest = None;
                cache.cached_latest_stable = None;
                cache.include_prerelease = false;
                save_cache(state_dir, &cache);
                return Ok((None, now_ms));
            }
            ConditionalFetch::Ok { value, etag, .. } => {
                let release = (!value.draft).then_some(value);
                cache.etag_latest = etag;
                cache.cached_latest_stable = release.clone();
                cache.checked_at = Some(now_ms);
                cache.include_prerelease = false;
                save_cache(state_dir, &cache);
                return Ok((release, now_ms));
            }
        }
    }

    // include_prerelease == true: fetch page 1 of /releases AND best-effort merge /releases/latest.
    let list_url = format!(
        "{api_base}/repos/{GITHUB_REPO}/releases?per_page={PRERELEASE_CHECK_PER_PAGE}&page=1"
    );
    let list_etag = cache
        .cached_latest_all
        .as_ref()
        .and(cache.etag_list.as_deref());
    let latest_etag = cache
        .cached_latest_stable
        .as_ref()
        .and(cache.etag_latest.as_deref());

    let (list_res, latest_res) = tokio::join!(
        fetch_json::<Vec<GithubRelease>>(&list_url, proxy, list_etag),
        fetch_json::<GithubRelease>(&latest_url, proxy, latest_etag),
    );

    let list_fetch = list_res?;
    let mut latest_not_modified = false;
    let mut stable_candidate: Option<GithubRelease> = None;

    match latest_res {
        Ok(ConditionalFetch::NotModified) => {
            latest_not_modified = true;
            stable_candidate = cache.cached_latest_stable.clone();
        }
        Ok(ConditionalFetch::NotFound) => {
            cache.etag_latest = None;
            cache.cached_latest_stable = None;
        }
        Ok(ConditionalFetch::Ok { value, etag, .. }) => {
            let rel = (!value.draft).then_some(value);
            cache.etag_latest = etag;
            cache.cached_latest_stable = rel.clone();
            stable_candidate = rel;
        }
        Err(e) => {
            tracing::debug!("best-effort /releases/latest merge failed: {e}");
            stable_candidate = cache.cached_latest_stable.clone();
        }
    }

    match list_fetch {
        ConditionalFetch::NotModified => {
            let mut candidates = Vec::new();
            if let Some(prev) = cache.cached_latest_all.clone() {
                candidates.push(prev);
            }
            if !latest_not_modified && let Some(stable) = stable_candidate {
                candidates.push(stable);
            }
            let winner = pick_highest_release(candidates);
            cache.cached_latest_all = winner.clone();
            cache.checked_at = Some(now_ms);
            cache.include_prerelease = true;
            save_cache(state_dir, &cache);
            Ok((winner, now_ms))
        }
        ConditionalFetch::NotFound => {
            cache.etag_list = None;
            cache.cached_latest_all = stable_candidate.clone();
            cache.checked_at = Some(now_ms);
            cache.include_prerelease = true;
            save_cache(state_dir, &cache);
            Ok((stable_candidate, now_ms))
        }
        ConditionalFetch::Ok { value, etag, .. } => {
            let mut candidates = value;
            if let Some(stable) = stable_candidate {
                candidates.push(stable);
            }
            let winner = pick_highest_release(candidates);
            cache.etag_list = etag;
            cache.cached_latest_all = winner.clone();
            cache.checked_at = Some(now_ms);
            cache.include_prerelease = true;
            save_cache(state_dir, &cache);
            Ok((winner, now_ms))
        }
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

/// Candidate tag names to query on GitHub: exact tag first, then normalized `v`-prefixed and
/// unprefixed fallbacks so callers can pass either `"v0.2.6"` or `"0.2.6"`.
fn tag_lookup_candidates(tag: &str) -> Vec<String> {
    let mut candidates = vec![tag.to_string()];
    let stripped = semver::strip_leading_v(tag);
    if !stripped.is_empty() {
        let v_prefixed = format!("v{stripped}");
        if v_prefixed != tag {
            candidates.push(v_prefixed);
        }
        if stripped != tag {
            candidates.push(stripped.to_string());
        }
    }
    candidates
}

/// Fetches a single non-draft release by tag, trying the exact tag first and falling back to
/// normalized `v`-prefixed / unprefixed forms on 404. Returns `Ok(None)` when not found.
pub async fn fetch_release_by_tag_opt(
    api_base: &str,
    proxy: &ProxyConfig,
    tag: &str,
) -> Result<Option<GithubRelease>> {
    let tag = validate_tag(tag)?;
    for candidate in tag_lookup_candidates(tag) {
        let url = format!("{api_base}/repos/{GITHUB_REPO}/releases/tags/{candidate}");
        match fetch_json::<GithubRelease>(&url, proxy, None).await? {
            ConditionalFetch::Ok { value, .. } if !value.draft => return Ok(Some(value)),
            ConditionalFetch::Ok { .. } | ConditionalFetch::NotFound => continue,
            ConditionalFetch::NotModified => {
                bail!("unexpected 304 Not Modified without ETag")
            }
        }
    }
    Ok(None)
}

/// Fetches a single non-draft release by tag (with optional leading `v`/`V` normalization).
pub async fn fetch_release_by_tag(
    api_base: &str,
    proxy: &ProxyConfig,
    tag: &str,
) -> Result<GithubRelease> {
    let tag = validate_tag(tag)?;
    fetch_release_by_tag_opt(api_base, proxy, tag)
        .await?
        .ok_or_else(|| anyhow!("release {tag:?} not found"))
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
        .unwrap_or_else(|| r.tag_name.clone());
    let has_matching_asset = match (target, kind) {
        (Some(t), Some(k)) => release_has_matching_assets(&r.assets, k, &r.tag_name, t),
        _ => false,
    };
    ReleaseSummary {
        is_current: semver::same_version(&r.tag_name, current_version),
        tag: r.tag_name,
        name,
        body: r.body.unwrap_or_default(),
        published_at: r.published_at.unwrap_or_default(),
        html_url: r.html_url,
        prerelease: r.prerelease,
        has_matching_asset,
    }
}

fn compare_releases_desc(a: &GithubRelease, b: &GithubRelease) -> std::cmp::Ordering {
    match (SemVer::parse(&a.tag_name), SemVer::parse(&b.tag_name)) {
        (Some(av), Some(bv)) => bv
            .cmp(&av)
            .then_with(|| b.published_at.cmp(&a.published_at))
            .then_with(|| b.tag_name.cmp(&a.tag_name)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b
            .published_at
            .cmp(&a.published_at)
            .then_with(|| b.tag_name.cmp(&a.tag_name)),
    }
}

/// Paginated GitHub release list sorted by strict SemVer descending (with `published_at` and
/// `tag_name` tie-breakers). Scans up to `MAX_CATALOG_PAGES` pages of `GITHUB_CATALOG_PER_PAGE`
/// items (500 releases), filters drafts (and prereleases when `include_prerelease == false`),
/// deduplicates by `tag_name`, and slices the requested page.
#[allow(clippy::too_many_arguments)]
pub async fn list_releases(
    api_base: &str,
    proxy: &ProxyConfig,
    page: Option<u32>,
    per_page: Option<u32>,
    include_prerelease: bool,
    current_version: &str,
    target: Option<&str>,
    kind: Option<PackageKind>,
) -> Result<ReleaseListPage> {
    let requested_page = page.unwrap_or(1).max(1);
    let per_page = per_page.unwrap_or(15).clamp(1, 30);

    let mut collected = Vec::new();
    let mut seen_tags = HashSet::new();

    for gh_page in 1..=MAX_CATALOG_PAGES {
        let url = format!(
            "{api_base}/repos/{GITHUB_REPO}/releases?per_page={GITHUB_CATALOG_PER_PAGE}&page={gh_page}"
        );
        match fetch_json::<Vec<GithubRelease>>(&url, proxy, None).await? {
            ConditionalFetch::Ok {
                value,
                link_has_next,
                ..
            } => {
                let raw_len = value.len();
                for r in value {
                    if r.draft || (!include_prerelease && r.prerelease) {
                        continue;
                    }
                    if seen_tags.insert(r.tag_name.clone()) {
                        collected.push(r);
                    }
                }
                if !link_has_next && raw_len < GITHUB_CATALOG_PER_PAGE as usize {
                    break;
                }
            }
            ConditionalFetch::NotFound | ConditionalFetch::NotModified => break,
        }
    }

    collected.sort_by(compare_releases_desc);

    let total = collected.len();
    let start_idx = ((requested_page - 1) as usize).saturating_mul(per_page as usize);
    let has_more = start_idx.saturating_add(per_page as usize) < total;
    let releases = collected
        .into_iter()
        .skip(start_idx)
        .take(per_page as usize)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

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
                        resp.push_str("Content-Type: application/json\r\n");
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

    fn make_release(tag: &str, prerelease: bool, draft: bool) -> GithubRelease {
        GithubRelease {
            tag_name: tag.into(),
            name: Some(tag.into()),
            body: Some(format!("Notes for {tag}")),
            published_at: Some("2026-03-01T12:00:00Z".into()),
            html_url: format!("https://github.com/{GITHUB_REPO}/releases/tag/{tag}"),
            draft,
            prerelease,
            assets: vec![
                GithubAsset {
                    name: format!("ref-all-{tag}-x86_64-unknown-linux-gnu.tar.gz"),
                    browser_download_url: format!("https://example.test/{tag}.tar.gz"),
                    size: 1024,
                },
                GithubAsset {
                    name: "SHA256SUMS".into(),
                    browser_download_url: "https://example.test/SHA256SUMS".into(),
                    size: 128,
                },
            ],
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

    #[tokio::test]
    async fn stable_check_uses_latest_endpoint_etag_304_and_cooldown() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let rel = make_release("v0.2.7", false, false);
        let rel_json = serde_json::to_string(&rel).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, inm| {
            assert_eq!(path, format!("/repos/{GITHUB_REPO}/releases/latest"));
            hits_clone.fetch_add(1, Ordering::SeqCst);
            if inm == Some("\"etag-v027\"") {
                return (304, vec![], String::new());
            }
            (
                200,
                vec![("ETag", "\"etag-v027\"".into())],
                rel_json.clone(),
            )
        }))
        .await;

        let state = temp_state_dir("etag");
        let t0 = 1_760_000_000_000i64;

        // First call hits network and stores ETag + payload.
        let (got, ts) =
            check_latest_release(&base, &ProxyConfig::Direct, Some(&state), false, false, t0)
                .await
                .unwrap();
        assert_eq!(got.unwrap().tag_name, "v0.2.7");
        assert_eq!(ts, t0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Second non-forced call within 6h reuses cache with ZERO network hits.
        let (got2, ts2) = check_latest_release(
            &base,
            &ProxyConfig::Direct,
            Some(&state),
            false,
            false,
            t0 + 60_000,
        )
        .await
        .unwrap();
        assert_eq!(got2.unwrap().tag_name, "v0.2.7");
        assert_eq!(ts2, t0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Forced call sends If-None-Match, gets 304 Not Modified, refreshes checked_at.
        let t1 = t0 + 120_000;
        let (got3, ts3) =
            check_latest_release(&base, &ProxyConfig::Direct, Some(&state), true, false, t1)
                .await
                .unwrap();
        assert_eq!(got3.unwrap().tag_name, "v0.2.7");
        assert_eq!(ts3, t1);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        server.abort();
        let _ = std::fs::remove_dir_all(state);
    }

    #[tokio::test]
    async fn prerelease_check_merges_list_and_latest_ignoring_drafts() {
        let list = vec![
            make_release("v0.9.0-draft", true, true),
            make_release("v0.2.7-rc.2", true, false),
            make_release("v0.2.7-rc.10", true, false),
        ];
        let latest = make_release("v0.2.7", false, false);
        let list_json = serde_json::to_string(&list).unwrap();
        let latest_json = serde_json::to_string(&latest).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            if path.contains("/releases/latest") {
                (200, vec![], latest_json.clone())
            } else {
                (200, vec![], list_json.clone())
            }
        }))
        .await;

        let state = temp_state_dir("premerge");
        let (got, _) =
            check_latest_release(&base, &ProxyConfig::Direct, Some(&state), true, true, 1000)
                .await
                .unwrap();
        // Draft v0.9.0-draft ignored; v0.2.7 > v0.2.7-rc.10 > v0.2.7-rc.2.
        assert_eq!(got.unwrap().tag_name, "v0.2.7");

        server.abort();
        let _ = std::fs::remove_dir_all(state);
    }

    #[tokio::test]
    async fn list_releases_auto_skips_all_prerelease_pages() {
        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            if path.ends_with("&page=1") {
                let items: Vec<_> = (1..=30)
                    .map(|i| make_release(&format!("v0.2.8-rc.{i}"), true, false))
                    .collect();
                (
                    200,
                    vec![(
                        "Link",
                        "<https://api.github.com/repos/GDNDZZK/ref/releases?page=2>; rel=\"next\""
                            .into(),
                    )],
                    serde_json::to_string(&items).unwrap(),
                )
            } else if path.ends_with("&page=2") {
                let items: Vec<_> = (31..=60)
                    .map(|i| make_release(&format!("v0.2.8-rc.{i}"), true, false))
                    .collect();
                (
                    200,
                    vec![(
                        "Link",
                        "<https://api.github.com/repos/GDNDZZK/ref/releases?page=3>; rel=\"next\""
                            .into(),
                    )],
                    serde_json::to_string(&items).unwrap(),
                )
            } else {
                let items = vec![
                    make_release("v0.2.7", false, false),
                    make_release("v0.2.6", false, false),
                ];
                (200, vec![], serde_json::to_string(&items).unwrap())
            }
        }))
        .await;

        let page = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(1),
            Some(15),
            false,
            "0.2.6",
            Some("x86_64-unknown-linux-gnu"),
            Some(PackageKind::All),
        )
        .await
        .unwrap();

        assert_eq!(page.page, 1);
        assert!(!page.include_prerelease);
        assert!(!page.has_more);
        assert_eq!(page.next_page, None);
        assert_eq!(page.releases.len(), 2);
        assert_eq!(page.releases[0].tag, "v0.2.7");
        assert!(!page.releases[0].is_current);
        assert!(page.releases[0].has_matching_asset);
        assert_eq!(page.releases[1].tag, "v0.2.6");
        assert!(page.releases[1].is_current);

        server.abort();
    }

    #[tokio::test]
    async fn list_releases_sorts_by_semver_desc_and_paginates_cleanly() {
        let payload = serde_json::to_string(&vec![
            make_release("v0.2.7-rc.9", true, false),
            make_release("v0.2.7-rc.8", true, false),
            make_release("v0.2.7-rc.10", true, true),
            make_release("v0.2.7-rc.10", true, false),
            make_release("v0.2.7-rc.9", true, false),
            make_release("v0.2.8-draft", true, true),
            make_release("v0.2.7-rc.7", true, false),
            make_release("v0.2.7", false, false),
        ])
        .unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            assert!(
                path.contains(&format!("per_page={GITHUB_CATALOG_PER_PAGE}&page=1")),
                "unexpected request path: {path}"
            );
            (200, vec![], payload.clone())
        }))
        .await;

        let p1 = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(1),
            Some(3),
            true,
            "0.2.7-rc.9",
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(p1.page, 1);
        assert!(p1.include_prerelease);
        assert!(p1.has_more);
        assert_eq!(p1.next_page, Some(2));
        let p1_tags: Vec<&str> = p1.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(p1_tags, vec!["v0.2.7", "v0.2.7-rc.10", "v0.2.7-rc.9"]);

        let p2 = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(2),
            Some(3),
            true,
            "0.2.7-rc.9",
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(p2.page, 2);
        assert!(p2.include_prerelease);
        assert!(!p2.has_more);
        assert_eq!(p2.next_page, None);
        let p2_tags: Vec<&str> = p2.releases.iter().map(|r| r.tag.as_str()).collect();
        assert_eq!(p2_tags, vec!["v0.2.7-rc.8", "v0.2.7-rc.7"]);

        let p3 = list_releases(
            &base,
            &ProxyConfig::Direct,
            Some(3),
            Some(3),
            true,
            "0.2.7-rc.9",
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(p3.page, 3);
        assert!(p3.include_prerelease);
        assert!(!p3.has_more);
        assert_eq!(p3.next_page, None);
        assert!(p3.releases.is_empty());

        server.abort();
    }

    #[test]
    fn compare_releases_desc_orders_semver_before_non_semver_by_published_at() {
        let with_date = |tag: &str, published_at: Option<&str>| {
            let mut r = make_release(tag, false, false);
            r.published_at = published_at.map(str::to_string);
            r
        };

        let mut items = [
            with_date("legacy-none", None),
            with_date("legacy-old", Some("2026-03-01T00:00:00Z")),
            with_date("legacy-new", Some("2026-05-01T00:00:00Z")),
            with_date("legacy-tie-a", Some("2026-04-01T00:00:00Z")),
            with_date("legacy-tie-b", Some("2026-04-01T00:00:00Z")),
            with_date("v0.2.7-rc.9", Some("2026-03-01T12:00:00Z")),
            with_date("v0.2.7-rc.10", Some("2026-03-01T10:00:00Z")),
            with_date("v0.2.7+a", Some("2026-03-01T10:00:00Z")),
            with_date("v0.2.7+b", Some("2026-03-01T10:00:00Z")),
            with_date("v0.2.7+newer", Some("2026-03-02T00:00:00Z")),
        ];

        for a in &items {
            assert_eq!(compare_releases_desc(a, a), std::cmp::Ordering::Equal);
            for b in &items {
                assert_eq!(
                    compare_releases_desc(a, b),
                    compare_releases_desc(b, a).reverse()
                );
            }
        }

        items.sort_by(compare_releases_desc);
        let tags: Vec<&str> = items.iter().map(|r| r.tag_name.as_str()).collect();
        assert_eq!(
            tags,
            vec![
                "v0.2.7+newer",
                "v0.2.7+b",
                "v0.2.7+a",
                "v0.2.7-rc.10",
                "v0.2.7-rc.9",
                "legacy-new",
                "legacy-tie-b",
                "legacy-tie-a",
                "legacy-old",
                "legacy-none",
            ]
        );
    }

    #[tokio::test]
    async fn fetch_release_by_tag_normalizes_leading_v_and_rejects_invalid_tags() {
        let v026 = serde_json::to_string(&make_release("v0.2.6", false, false)).unwrap();
        let plain = serde_json::to_string(&make_release("0.2.5-plain", true, false)).unwrap();
        let draft = serde_json::to_string(&make_release("v0.2.9-draft", true, true)).unwrap();

        let (base, server) = start_mock_server(Arc::new(move |path, _| {
            if path == format!("/repos/{GITHUB_REPO}/releases/tags/v0.2.6") {
                (200, vec![], v026.clone())
            } else if path == format!("/repos/{GITHUB_REPO}/releases/tags/0.2.5-plain") {
                (200, vec![], plain.clone())
            } else if path == format!("/repos/{GITHUB_REPO}/releases/tags/v0.2.9-draft") {
                (200, vec![], draft.clone())
            } else {
                (404, vec![], r#"{"message":"Not Found"}"#.into())
            }
        }))
        .await;

        let exact = fetch_release_by_tag(&base, &ProxyConfig::Direct, "v0.2.6")
            .await
            .unwrap();
        assert_eq!(exact.tag_name, "v0.2.6");

        let without_v = fetch_release_by_tag(&base, &ProxyConfig::Direct, "0.2.6")
            .await
            .unwrap();
        assert_eq!(without_v.tag_name, "v0.2.6");

        let upper_v = fetch_release_by_tag(&base, &ProxyConfig::Direct, "V0.2.6")
            .await
            .unwrap();
        assert_eq!(upper_v.tag_name, "v0.2.6");

        let stripped_v = fetch_release_by_tag(&base, &ProxyConfig::Direct, "v0.2.5-plain")
            .await
            .unwrap();
        assert_eq!(stripped_v.tag_name, "0.2.5-plain");

        let draft_opt = fetch_release_by_tag_opt(&base, &ProxyConfig::Direct, "v0.2.9-draft")
            .await
            .unwrap();
        assert!(draft_opt.is_none());
        assert!(
            fetch_release_by_tag(&base, &ProxyConfig::Direct, "v0.2.9-draft")
                .await
                .is_err()
        );

        for bad in ["", "   ", "../secret", "v0.2.6?x=1", "v0.2.6 bad"] {
            let err = fetch_release_by_tag(&base, &ProxyConfig::Direct, bad)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains("invalid release tag"), "{bad:?}: {err}");
        }

        server.abort();
    }
}
