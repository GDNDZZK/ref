//! Global shared LRU cache and Cookie-authenticated HTTP delivery for authorized chat images.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use image::ImageFormat;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::channel::to_hex;
use crate::guard::origin_matches_host;
use crate::routes::AppState;
use crate::token::random_hex;
use crate::tunnel::PendingImage;

const PREFIX: &str = "/api/image/v1/";
const COOKIE_NAME: &str = "ref_img";
const EXPORT_HEADER: &str = "x-ref-image-export";
const IDLE_TTL: Duration = Duration::from_secs(10 * 60);
const BIND_TTL: Duration = Duration::from_secs(60);
const COOKIE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(30);
const MIB: usize = 1024 * 1024;
const MAX_OBJECTS: usize = 1024;
const MAX_BYTES: usize = 512 * MIB;
const MAX_IMAGE_BYTES: usize = 48 * MIB;
const MAX_MARKDOWN_BYTES: usize = 20 * MIB;
const MAX_CODES: usize = 1024;
const MAX_COOKIES: usize = 512;

#[derive(Debug)]
pub(crate) enum ImageError {
    Busy,
    Invalid,
    Limit,
    Unbound,
    ReadOnly,
}

impl ImageError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Busy => "preview_busy",
            Self::Invalid => "preview_invalid_image",
            Self::Limit => "preview_limit",
            Self::Unbound => "preview_unbound",
            Self::ReadOnly => ref_proto::ERR_READ_ONLY,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Link {
    object: String,
    mime: &'static str,
    size: usize,
    bind: String,
    stable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessRole {
    Owner,
    Observer,
}

impl AccessRole {
    fn from_readonly(readonly: bool) -> Self {
        if readonly {
            Self::Observer
        } else {
            Self::Owner
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Owner => "owner-v1",
            Self::Observer => "observer-v1",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResourceVariant {
    OriginalV1,
    ObserverV1,
}

impl ResourceVariant {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OriginalV1 => "original-v1",
            Self::ObserverV1 => "observer-v1",
        }
    }

    fn allows(self, readonly: bool) -> bool {
        match self {
            Self::OriginalV1 => !readonly,
            Self::ObserverV1 => readonly,
        }
    }
}

fn stable_object_id(role: AccessRole, mime: &str, data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ref-img/v1\0");
    hasher.update(role.tag().as_bytes());
    hasher.update(b"\0");
    hasher.update(mime.as_bytes());
    hasher.update(b"\0");
    hasher.update(data);
    let digest: [u8; 32] = hasher.finalize().into();
    to_hex(&digest)
}

struct BudgetedBytes {
    data: Vec<u8>,
    charged: usize,
    live_bytes: Arc<AtomicUsize>,
}

impl BudgetedBytes {
    fn new(data: Vec<u8>, live_bytes: Arc<AtomicUsize>) -> Self {
        let charged = data.len();
        live_bytes.fetch_add(charged, Ordering::AcqRel);
        Self {
            data,
            charged,
            live_bytes,
        }
    }
}

impl AsRef<[u8]> for BudgetedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for BudgetedBytes {
    fn drop(&mut self) {
        self.live_bytes.fetch_sub(self.charged, Ordering::AcqRel);
    }
}

struct CachedObject {
    bytes: Bytes,
    mime: &'static str,
    etag: String,
    stable: bool,
    observer_allowed: bool,
    expires: Instant,
    last_used: u64,
}

struct BindCode {
    origin: String,
    role: AccessRole,
    expires: Instant,
    closed: CancellationToken,
}

struct CookieEntry {
    origin: String,
    role: AccessRole,
    expires: Instant,
}

struct StoreInner {
    tick: u64,
    total_bytes: usize,
    objects: HashMap<String, CachedObject>,
    codes: HashMap<[u8; 32], BindCode>,
    cookies: HashMap<[u8; 32], CookieEntry>,
}

impl StoreInner {
    fn new() -> Self {
        Self {
            tick: 0,
            total_bytes: 0,
            objects: HashMap::new(),
            codes: HashMap::new(),
            cookies: HashMap::new(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn prune(&mut self, now: Instant) {
        self.codes
            .retain(|_, code| code.expires > now && !code.closed.is_cancelled());
        self.cookies.retain(|_, cookie| cookie.expires > now);
        let mut freed = 0;
        self.objects.retain(|_, obj| {
            if obj.expires > now {
                true
            } else {
                freed += obj.bytes.len();
                false
            }
        });
        self.total_bytes = self.total_bytes.saturating_sub(freed);
    }

    fn evict_lru_object(&mut self) -> bool {
        let Some(oldest) = self
            .objects
            .iter()
            .min_by_key(|(_, obj)| obj.last_used)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        if let Some(removed) = self.objects.remove(&oldest) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
            true
        } else {
            false
        }
    }

    fn insert_code(&mut self, digest: [u8; 32], code: BindCode) {
        while self.codes.len() >= MAX_CODES {
            let Some(oldest) = self
                .codes
                .iter()
                .min_by_key(|(_, entry)| entry.expires)
                .map(|(k, _)| *k)
            else {
                break;
            };
            self.codes.remove(&oldest);
        }
        self.codes.insert(digest, code);
    }

    fn insert_cookie(&mut self, digest: [u8; 32], cookie: CookieEntry) {
        while self.cookies.len() >= MAX_COOKIES {
            let Some(oldest) = self
                .cookies
                .iter()
                .min_by_key(|(_, entry)| entry.expires)
                .map(|(k, _)| *k)
            else {
                break;
            };
            self.cookies.remove(&oldest);
        }
        self.cookies.insert(digest, cookie);
    }

    fn clear(&mut self) {
        self.objects.clear();
        self.codes.clear();
        self.cookies.clear();
        self.total_bytes = 0;
    }
}

pub(crate) struct ImageStore {
    inner: Mutex<StoreInner>,
    live_bytes: Arc<AtomicUsize>,
    max_objects: usize,
    max_bytes: usize,
}

impl ImageStore {
    pub(crate) fn new() -> Self {
        Self::with_limits(MAX_OBJECTS, MAX_BYTES)
    }

    fn with_limits(max_objects: usize, max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(StoreInner::new()),
            live_bytes: Arc::new(AtomicUsize::new(0)),
            max_objects,
            max_bytes,
        }
    }

    fn live_bytes(&self) -> usize {
        self.live_bytes.load(Ordering::Acquire)
    }

    fn prune(&self, now: Instant) {
        self.inner.lock().unwrap().prune(now);
    }

    pub(crate) async fn cleanup(self: Arc<Self>, shutdown: CancellationToken) {
        let mut interval = tokio::time::interval(CLEANUP_INTERVAL);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => self.prune(Instant::now()),
            }
        }
        self.inner.lock().unwrap().clear();
    }

    /// Called only on a permit-limited blocking worker. Decoding and hashing happen
    /// outside the store lock.
    pub(crate) fn prepare_data(
        &self,
        request: &PendingImage,
        expected_mime: &str,
        encoded: &str,
        resource: Option<ResourceVariant>,
    ) -> Result<Link, ImageError> {
        if request.deadline <= Instant::now() || request.closed.is_cancelled() {
            return Err(ImageError::Unbound);
        }
        if (request.readonly && request.markdown)
            || resource.is_some_and(|variant| !variant.allows(request.readonly))
        {
            return Err(ImageError::ReadOnly);
        }
        if resource.is_some() && (request.markdown || !request.uploaded_slot) {
            return Err(ImageError::Invalid);
        }
        let size = decoded_size(encoded, request.markdown || resource.is_some())?;
        let mut data = vec![0; size];
        let written = STANDARD
            .decode_slice(encoded, &mut data)
            .map_err(|_| ImageError::Invalid)?;
        let mime = match image::guess_format(&data) {
            Ok(ImageFormat::Png) => "image/png",
            Ok(ImageFormat::Jpeg) => "image/jpeg",
            Ok(ImageFormat::Gif) => "image/gif",
            Ok(ImageFormat::WebP) => "image/webp",
            _ => return Err(ImageError::Invalid),
        };
        if mime != expected_mime || written != size {
            return Err(ImageError::Invalid);
        }
        let role = AccessRole::from_readonly(request.readonly);
        let stable = !request.retry && !request.markdown;
        let object = if stable {
            stable_object_id(role, mime, &data)
        } else {
            random_hex()
        };
        let etag = format!("\"{object}\"");
        let bind = random_hex();
        let bind_digest: [u8; 32] = Sha256::digest(&bind).into();
        let now = Instant::now();
        if request.deadline <= now || request.closed.is_cancelled() {
            return Err(ImageError::Unbound);
        }
        let mut inner = self.inner.lock().unwrap();
        if request.closed.is_cancelled() {
            return Err(ImageError::Unbound);
        }
        inner.prune(now);
        let tick = inner.next_tick();
        if let Some(existing) = inner.objects.get_mut(&object) {
            existing.last_used = tick;
            existing.expires = now + IDLE_TTL;
            if role == AccessRole::Observer {
                existing.observer_allowed = true;
            }
        } else {
            if size > self.max_bytes || self.max_objects == 0 {
                return Err(ImageError::Busy);
            }
            while inner.objects.len() >= self.max_objects
                || inner.total_bytes.saturating_add(size) > self.max_bytes
                || self.live_bytes().saturating_add(size) > self.max_bytes
            {
                if !inner.evict_lru_object() {
                    return Err(ImageError::Busy);
                }
            }
            let bytes = Bytes::from_owner(BudgetedBytes::new(data, Arc::clone(&self.live_bytes)));
            inner.total_bytes += size;
            inner.objects.insert(
                object.clone(),
                CachedObject {
                    bytes,
                    mime,
                    etag,
                    stable,
                    observer_allowed: role == AccessRole::Observer,
                    expires: now + IDLE_TTL,
                    last_used: tick,
                },
            );
        }
        inner.insert_code(
            bind_digest,
            BindCode {
                origin: request.origin.clone(),
                role,
                expires: now + BIND_TTL,
                closed: request.closed.clone(),
            },
        );
        Ok(Link {
            object,
            mime,
            size,
            bind,
            stable,
        })
    }

    fn bind_code(
        &self,
        code: &str,
        origin: &str,
        existing_cookie: Option<&str>,
        existing_digests: &[[u8; 32]],
        now: Instant,
    ) -> Option<String> {
        let digest: [u8; 32] = Sha256::digest(code).into();
        let mut inner = self.inner.lock().unwrap();
        inner.prune(now);
        let entry = inner.codes.remove(&digest)?;
        if entry.expires <= now
            || entry.closed.is_cancelled()
            || !entry.origin.eq_ignore_ascii_case(origin)
        {
            return None;
        }
        if let Some(current) = existing_cookie {
            let current_digest: [u8; 32] = Sha256::digest(current).into();
            if let Some(cookie) = inner.cookies.get_mut(&current_digest)
                && cookie.expires > now
                && cookie.origin.eq_ignore_ascii_case(&entry.origin)
                && cookie.role == entry.role
            {
                cookie.expires = now + COOKIE_TTL;
                return Some(current.to_owned());
            }
        }
        for old_digest in existing_digests {
            inner.cookies.remove(old_digest);
        }
        let token = random_hex();
        let token_digest: [u8; 32] = Sha256::digest(&token).into();
        inner.insert_cookie(
            token_digest,
            CookieEntry {
                origin: entry.origin,
                role: entry.role,
                expires: now + COOKIE_TTL,
            },
        );
        Some(token)
    }

    fn revoke_cookies(&self, digests: &[[u8; 32]], origin: &str, now: Instant) {
        let mut inner = self.inner.lock().unwrap();
        inner.prune(now);
        for digest in digests {
            let matches_origin = inner
                .cookies
                .get(digest)
                .is_some_and(|cookie| cookie.origin.eq_ignore_ascii_case(origin));
            if matches_origin {
                inner.cookies.remove(digest);
            }
        }
    }

    fn get(
        &self,
        object: &str,
        origin: &str,
        cookie_digest: &[u8; 32],
        now: Instant,
    ) -> Option<(String, &'static str, bool, Bytes)> {
        let mut inner = self.inner.lock().unwrap();
        let cookie = inner.cookies.get(cookie_digest)?;
        if cookie.expires <= now || !cookie.origin.eq_ignore_ascii_case(origin) {
            return None;
        }
        let role = cookie.role;
        let tick = inner.next_tick();
        let obj = inner.objects.get_mut(object)?;
        if obj.expires <= now {
            return None;
        }
        if role == AccessRole::Observer && !obj.observer_allowed {
            return None;
        }
        obj.last_used = tick;
        obj.expires = now + IDLE_TTL;
        Some((obj.etag.clone(), obj.mime, obj.stable, obj.bytes.clone()))
    }
}

fn decoded_size(data: &str, capped_20m: bool) -> Result<usize, ImageError> {
    if data.len() > 64 * MIB {
        return Err(ImageError::Limit);
    }
    if data.is_empty() || !data.len().is_multiple_of(4) {
        return Err(ImageError::Invalid);
    }
    let padding = usize::from(data.ends_with('=')) + usize::from(data.ends_with("=="));
    let size = data.len() / 4 * 3 - padding;
    let limit = if capped_20m {
        MAX_MARKDOWN_BYTES
    } else {
        MAX_IMAGE_BYTES
    };
    if size > limit {
        return Err(ImageError::Limit);
    }
    Ok(size)
}

fn denied() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CACHE_CONTROL, "no-store")],
        (),
    )
        .into_response()
}

/// Outside the Host guard and method routers, inside the security headers.
/// Normalizes 4xx/5xx on `/api/image/...` to an empty 404 `no-store`.
pub(crate) async fn normalize_errors(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let image = path == "/api/image" || path.starts_with("/api/image/");
    let response = next.run(req).await;
    if image && (response.status().is_client_error() || response.status().is_server_error()) {
        denied()
    } else {
        response
    }
}

fn hex_id(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn single<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    if headers.get_all(name).iter().nth(1).is_some() {
        return None;
    }
    headers.get(name)?.to_str().ok()
}

fn is_export_request(headers: &HeaderMap) -> bool {
    headers.contains_key(EXPORT_HEADER)
}

fn optional_header_is(headers: &HeaderMap, name: &'static str, expected: &str) -> bool {
    !headers.contains_key(name) || single(headers, name) == Some(expected)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Endpoint {
    Bind,
    Logout,
    Serve,
}

fn address(req: &Request, tls: bool, endpoint: Endpoint) -> Option<(&str, String)> {
    let uri = req.uri();
    if uri.query().is_some() || uri.authority().is_some() {
        return None;
    }
    let tail = uri.path().strip_prefix(PREFIX)?;
    if tail.contains('/') {
        return None;
    }
    let valid_tail = match endpoint {
        Endpoint::Bind => tail == "bind",
        Endpoint::Logout => tail == "logout",
        Endpoint::Serve => hex_id(tail),
    };
    if !valid_tail {
        return None;
    }
    let headers = req.headers();
    let host = single(headers, "host")?;
    let is_post = endpoint != Endpoint::Serve;
    if is_post || headers.contains_key(header::ORIGIN) {
        let origin = single(headers, "origin")?;
        if !origin_matches_host(origin, host, tls) {
            return None;
        }
    }
    if headers.contains_key(header::RANGE) {
        return None;
    }
    if is_export_request(headers) {
        if endpoint != Endpoint::Serve
            || req.method() != Method::GET
            || single(headers, EXPORT_HEADER) != Some("1")
            || single(headers, "sec-fetch-site") != Some("same-origin")
            || single(headers, "sec-fetch-mode") != Some("same-origin")
            || single(headers, "sec-fetch-dest") != Some("empty")
        {
            return None;
        }
    } else {
        let expected_dest = if is_post { "empty" } else { "image" };
        if !optional_header_is(headers, "sec-fetch-site", "same-origin")
            || !optional_header_is(headers, "sec-fetch-dest", expected_dest)
            || (headers.contains_key("sec-fetch-mode")
                && single(headers, "sec-fetch-mode")? == "navigate")
        {
            return None;
        }
    }
    let scheme = if tls { "https" } else { "http" };
    Some((tail, format!("{scheme}://{host}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    bind: String,
}

fn is_json_content_type(value: &str) -> bool {
    let mut parts = value.split(';');
    let Some(media) = parts.next() else {
        return false;
    };
    if !media.trim().eq_ignore_ascii_case("application/json") {
        return false;
    }
    let mut seen_charset = false;
    for param in parts {
        let param = param.trim();
        if param.is_empty() {
            return false;
        }
        let Some((name, val)) = param.split_once('=') else {
            return false;
        };
        if seen_charset || !name.trim().eq_ignore_ascii_case("charset") {
            return false;
        }
        let val = val.trim();
        let val = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(val);
        if !val.eq_ignore_ascii_case("utf-8") {
            return false;
        }
        seen_charset = true;
    }
    true
}

fn set_cookie_header(value: &str, max_age: u64, tls: bool) -> String {
    let secure = if tls { "; Secure" } else { "" };
    format!(
        "{COOKIE_NAME}={value}; Path={PREFIX}; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"
    )
}

pub(crate) async fn bind(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let tls = state.hosts.tls();
    let Some((_, origin)) = address(&req, tls, Endpoint::Bind) else {
        return denied();
    };
    if req.method() != Method::POST
        || !single(req.headers(), "content-type").is_some_and(is_json_content_type)
        || req.headers().contains_key(header::CONTENT_ENCODING)
    {
        return denied();
    }
    let existing_value = credential_value(req.headers()).map(str::to_owned);
    let existing_digests = all_credential_digests(req.headers());
    let Ok(Ok(body)) = tokio::time::timeout(BIND_TTL, to_bytes(req.into_body(), 256)).await else {
        return denied();
    };
    // A derived struct deserializer would also accept a positional JSON array.
    if !body.trim_ascii_start().starts_with(b"{") {
        return denied();
    }
    let Ok(body) = serde_json::from_slice::<Binding>(&body) else {
        return denied();
    };
    if !hex_id(&body.bind) || state.shutdown.is_cancelled() {
        return denied();
    }
    let Some(value) = state.images.bind_code(
        &body.bind,
        &origin,
        existing_value.as_deref(),
        &existing_digests,
        Instant::now(),
    ) else {
        return denied();
    };
    let cookie = set_cookie_header(&value, COOKIE_TTL.as_secs(), tls);
    (
        StatusCode::NO_CONTENT,
        [
            (header::CACHE_CONTROL, "no-store".to_string()),
            (header::SET_COOKIE, cookie),
        ],
        (),
    )
        .into_response()
}

pub(crate) async fn logout(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let tls = state.hosts.tls();
    let Some((_, origin)) = address(&req, tls, Endpoint::Logout) else {
        return denied();
    };
    if req.method() != Method::POST || state.shutdown.is_cancelled() {
        return denied();
    }
    let digests = all_credential_digests(req.headers());
    state
        .images
        .revoke_cookies(&digests, &origin, Instant::now());
    let cookie = set_cookie_header("", 0, tls);
    (
        StatusCode::NO_CONTENT,
        [
            (header::CACHE_CONTROL, "no-store".to_string()),
            (header::SET_COOKIE, cookie),
        ],
        (),
    )
        .into_response()
}

fn credential_value(headers: &HeaderMap) -> Option<&str> {
    let is_target = |name: &[u8]| name == COOKIE_NAME.as_bytes();
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        for raw in header.as_bytes().split(|&b| b == b';') {
            let pair = raw.trim_ascii();
            let Some(eq) = pair.iter().position(|&b| b == b'=') else {
                if is_target(pair) {
                    return None;
                }
                continue;
            };
            if !is_target(pair[..eq].trim_ascii()) {
                continue;
            }
            let Ok(value) = std::str::from_utf8(pair[eq + 1..].trim_ascii()) else {
                return None;
            };
            if found.is_some() || !hex_id(value) {
                return None;
            }
            found = Some(value);
        }
    }
    found
}

fn all_credential_digests(headers: &HeaderMap) -> Vec<[u8; 32]> {
    let is_target = |name: &[u8]| name == COOKIE_NAME.as_bytes();
    let mut digests = Vec::new();
    for header in headers.get_all(header::COOKIE) {
        for raw in header.as_bytes().split(|&b| b == b';') {
            let pair = raw.trim_ascii();
            let Some(eq) = pair.iter().position(|&b| b == b'=') else {
                continue;
            };
            if !is_target(pair[..eq].trim_ascii()) {
                continue;
            }
            let Ok(value) = std::str::from_utf8(pair[eq + 1..].trim_ascii()) else {
                continue;
            };
            if hex_id(value) {
                digests.push(Sha256::digest(value).into());
            }
        }
    }
    digests
}

fn credential(headers: &HeaderMap) -> Option<[u8; 32]> {
    credential_value(headers).map(|value| Sha256::digest(value).into())
}

fn matches_etag(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|line| line.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag)
}

pub(crate) async fn serve(State(state): State<Arc<AppState>>, req: Request) -> Response {
    // Axum also dispatches HEAD to GET handlers.
    if req.method() != Method::GET || state.shutdown.is_cancelled() {
        return denied();
    }
    let Some((object, origin)) = address(&req, state.hosts.tls(), Endpoint::Serve) else {
        return denied();
    };
    let Some(digest) = credential(req.headers()) else {
        return denied();
    };
    let Some((etag, mime, stable, bytes)) =
        state.images.get(object, &origin, &digest, Instant::now())
    else {
        return denied();
    };
    let export = is_export_request(req.headers());
    let mut response = if !export && matches_etag(req.headers(), &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let len = bytes.len();
        let mut response = bytes.into_response();
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        headers.insert(header::CONTENT_LENGTH, len.into());
        response
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if !export && stable {
            "private, max-age=604800, immutable"
        } else {
            "private, no-store"
        }),
    );
    headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    if !export {
        headers.insert(header::ETAG, etag.parse().unwrap());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tokio::sync::Semaphore;

    const ORIGIN: &str = "http://127.0.0.1:8800";
    const PNG_A: &[u8] = b"\x89PNG\r\n\x1a\nAAAA";
    const PNG_B: &[u8] = b"\x89PNG\r\n\x1a\nBBBB";
    const PNG_C: &[u8] = b"\x89PNG\r\n\x1a\nCCCC";

    fn pending(readonly: bool, markdown: bool, retry: bool) -> PendingImage {
        PendingImage {
            id: 1,
            origin: ORIGIN.into(),
            readonly,
            markdown,
            uploaded_slot: !markdown,
            retry,
            deadline: Instant::now() + Duration::from_secs(60),
            closed: CancellationToken::new(),
        }
    }

    fn test_app_state(store: Arc<ImageStore>) -> Arc<AppState> {
        use crate::tunnel::{HANDSHAKE_TIMEOUT, Heartbeat, MAX_ACTIVE, MAX_HANDSHAKES};

        Arc::new(AppState {
            key: crate::key::Key::new("http test fixture".into(), [0; crate::channel::SALT_LEN]),
            observer_key: None,
            handshakes: Arc::new(Semaphore::new(MAX_HANDSHAKES)),
            active: Arc::new(Semaphore::new(MAX_ACTIVE)),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            hosts: crate::guard::HostPolicy::new("127.0.0.1", 8800, false),
            images: store,
            cwd: String::new(),
            upstream: crate::upstream::Upstream::explicit(String::new(), None, None),
            heartbeat: Heartbeat::DEFAULT,
            shutdown: CancellationToken::new(),
            tunnels: crate::routes::TunnelGroup::new(),
        })
    }

    #[test]
    fn stable_url_reuses_memory_and_separates_roles() {
        let store = ImageStore::new();
        let encoded = STANDARD.encode(PNG_A);

        let first = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &encoded,
                Some(ResourceVariant::OriginalV1),
            )
            .unwrap();
        let second = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &encoded,
                Some(ResourceVariant::OriginalV1),
            )
            .unwrap();
        assert!(first.stable && second.stable);
        assert_eq!(first.object, second.object);
        assert_ne!(first.bind, second.bind);

        // Reusing an existing stable object must not double-count memory budget.
        {
            let inner = store.inner.lock().unwrap();
            assert_eq!(inner.objects.len(), 1);
            assert_eq!(inner.total_bytes, PNG_A.len());
        }

        // Observer role gets a distinct deterministic URL and cannot collide with owner.
        let obs = store
            .prepare_data(
                &pending(true, false, false),
                "image/png",
                &encoded,
                Some(ResourceVariant::ObserverV1),
            )
            .unwrap();
        assert!(obs.stable);
        assert_ne!(obs.object, first.object);

        // Role mismatches and observer markdown previews are rejected.
        assert!(matches!(
            store.prepare_data(
                &pending(true, false, false),
                "image/png",
                &encoded,
                Some(ResourceVariant::OriginalV1)
            ),
            Err(ImageError::ReadOnly)
        ));
        assert!(matches!(
            store.prepare_data(
                &pending(false, false, false),
                "image/png",
                &encoded,
                Some(ResourceVariant::ObserverV1)
            ),
            Err(ImageError::ReadOnly)
        ));
        assert!(matches!(
            store.prepare_data(&pending(true, true, false), "image/png", &encoded, None),
            Err(ImageError::ReadOnly)
        ));

        // Retry and markdown produce non-stable random objects.
        let retried = store
            .prepare_data(&pending(false, false, true), "image/png", &encoded, None)
            .unwrap();
        let md = store
            .prepare_data(&pending(false, true, false), "image/png", &encoded, None)
            .unwrap();
        assert!(!retried.stable && !md.stable);
        assert_ne!(retried.object, first.object);
        assert_ne!(md.object, first.object);
    }

    #[test]
    fn lru_eviction_and_idle_ttl() {
        let store = ImageStore::with_limits(2, PNG_A.len() * 2);
        let a = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &STANDARD.encode(PNG_A),
                None,
            )
            .unwrap();
        let b = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &STANDARD.encode(PNG_B),
                None,
            )
            .unwrap();
        let now = Instant::now();
        let cookie = store.bind_code(&a.bind, ORIGIN, None, &[], now).unwrap();
        let digest: [u8; 32] = Sha256::digest(&cookie).into();

        // Touch `a` so `b` becomes least recently used.
        assert!(store.get(&a.object, ORIGIN, &digest, now).is_some());

        let c = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &STANDARD.encode(PNG_C),
                None,
            )
            .unwrap();
        assert!(store.get(&a.object, ORIGIN, &digest, now).is_some());
        assert!(store.get(&b.object, ORIGIN, &digest, now).is_none());
        assert!(store.get(&c.object, ORIGIN, &digest, now).is_some());
        assert_eq!(store.inner.lock().unwrap().total_bytes, PNG_A.len() * 2);

        // Idle TTL expires unused objects on prune.
        let future = now + IDLE_TTL + Duration::from_secs(1);
        assert!(store.get(&a.object, ORIGIN, &digest, future).is_none());
        store.prune(future);
        let inner = store.inner.lock().unwrap();
        assert!(inner.objects.is_empty());
        assert_eq!(inner.total_bytes, 0);
        drop(inner);
        assert_eq!(store.live_bytes(), 0);
    }

    #[test]
    fn in_flight_get_holds_memory_budget_until_dropped() {
        let store = ImageStore::with_limits(4, PNG_A.len() * 2);
        let a = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &STANDARD.encode(PNG_A),
                None,
            )
            .unwrap();
        let b = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &STANDARD.encode(PNG_B),
                None,
            )
            .unwrap();
        let now = Instant::now();
        let cookie = store.bind_code(&a.bind, ORIGIN, None, &[], now).unwrap();
        let digest: [u8; 32] = Sha256::digest(&cookie).into();

        // Simulate slow HTTP GET responses retaining cloned Bytes across eviction and expiry.
        let (_, _, _, held_a) = store.get(&a.object, ORIGIN, &digest, now).unwrap();
        let (_, _, _, held_b) = store.get(&b.object, ORIGIN, &digest, now).unwrap();
        assert_eq!(store.live_bytes(), PNG_A.len() * 2);

        // Both entries are live in flight: even after cache eviction, inserting C must fail
        // rather than exceeding max_bytes.
        assert!(matches!(
            store.prepare_data(
                &pending(false, false, false),
                "image/png",
                &STANDARD.encode(PNG_C),
                None,
            ),
            Err(ImageError::Busy)
        ));
        assert_eq!(store.inner.lock().unwrap().total_bytes, 0);
        assert_eq!(store.live_bytes(), PNG_A.len() * 2);

        // Dropping one slow GET frees its budgeted bytes so C can be admitted.
        drop(held_a);
        assert_eq!(store.live_bytes(), PNG_B.len());
        let c = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &STANDARD.encode(PNG_C),
                None,
            )
            .unwrap();
        assert_eq!(store.live_bytes(), PNG_B.len() + PNG_C.len());

        // Expiring C does not release live_bytes while a GET still holds it.
        let (_, _, _, held_c) = store.get(&c.object, ORIGIN, &digest, now).unwrap();
        store.prune(now + IDLE_TTL + Duration::from_secs(1));
        assert_eq!(store.inner.lock().unwrap().total_bytes, 0);
        assert_eq!(store.live_bytes(), PNG_B.len() + PNG_C.len());

        drop(held_b);
        drop(held_c);
        assert_eq!(store.live_bytes(), 0);
    }

    #[test]
    fn decoded_size_limits_and_validation() {
        let store = ImageStore::new();
        for bad in ["iVBORw0KGgp=", "AAAAAAAAAAA="] {
            assert!(matches!(
                store.prepare_data(&pending(false, false, false), "image/png", bad, None),
                Err(ImageError::Invalid)
            ));
        }
        let mut encoded = "A".repeat((20 * MIB).div_ceil(3) * 4 - 1);
        encoded.push('=');
        assert_eq!(decoded_size(&encoded, true).unwrap(), 20 * MIB);
        encoded.pop();
        encoded.push('A');
        assert!(matches!(
            decoded_size(&encoded, true),
            Err(ImageError::Limit)
        ));
        drop(encoded);
        let mut big = "A".repeat(64 * MIB);
        assert_eq!(decoded_size(&big, false).unwrap(), 48 * MIB);
        big.push_str("AA==");
        assert!(matches!(decoded_size(&big, false), Err(ImageError::Limit)));
    }

    #[tokio::test]
    async fn http_cookie_auth_roles_charset_and_etag() {
        let store = Arc::new(ImageStore::new());
        let state = test_app_state(store.clone());
        let encoded = STANDARD.encode(PNG_A);

        let owner_link = store
            .prepare_data(&pending(false, false, false), "image/png", &encoded, None)
            .unwrap();
        let obs_link = store
            .prepare_data(
                &pending(true, false, false),
                "image/png",
                &encoded,
                Some(ResourceVariant::ObserverV1),
            )
            .unwrap();
        let retry_link = store
            .prepare_data(&pending(false, false, true), "image/png", &encoded, None)
            .unwrap();

        // Bind with various valid Content-Type forms (case + charset=utf-8).
        let mut owner_cookie = String::new();
        for content_type in [
            "application/json",
            "APPLICATION/JSON",
            " application/json ; charset=utf-8 ",
            "Application/JSON; Charset=\"UTF-8\"",
        ] {
            let link = store
                .prepare_data(&pending(false, false, false), "image/png", &encoded, None)
                .unwrap();
            let req = axum::http::Request::builder()
                .method(Method::POST)
                .uri(format!("{PREFIX}bind"))
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(format!(r#"{{"bind":"{}"}}"#, link.bind)))
                .unwrap();
            let res = bind(State(state.clone()), req).await;
            assert_eq!(res.status(), StatusCode::NO_CONTENT, "{content_type}");
            let set_cookie = res.headers()[header::SET_COOKIE].to_str().unwrap();
            assert!(set_cookie.starts_with("ref_img="));
            assert!(set_cookie.contains("; Path=/api/image/v1/; HttpOnly; SameSite=Strict;"));
            owner_cookie = set_cookie.split_once(';').unwrap().0.to_owned();
        }

        // Invalid Content-Type or cross-origin bind requests are rejected.
        for content_type in [
            "text/plain",
            "application/json; charset=latin1",
            "application/json; foo=bar",
            "application/json;",
        ] {
            let req = axum::http::Request::builder()
                .method(Method::POST)
                .uri(format!("{PREFIX}bind"))
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(format!(r#"{{"bind":"{}"}}"#, owner_link.bind)))
                .unwrap();
            assert_eq!(
                bind(State(state.clone()), req).await.status(),
                StatusCode::NOT_FOUND
            );
        }
        let cross_bind = axum::http::Request::builder()
            .method(Method::POST)
            .uri(format!("{PREFIX}bind"))
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::ORIGIN, "http://evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(format!(r#"{{"bind":"{}"}}"#, owner_link.bind)))
            .unwrap();
        assert_eq!(
            bind(State(state.clone()), cross_bind).await.status(),
            StatusCode::NOT_FOUND
        );

        // Bind observer cookie.
        let obs_bind = axum::http::Request::builder()
            .method(Method::POST)
            .uri(format!("{PREFIX}bind"))
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(format!(r#"{{"bind":"{}"}}"#, obs_link.bind)))
            .unwrap();
        let obs_res = bind(State(state.clone()), obs_bind).await;
        assert_eq!(obs_res.status(), StatusCode::NO_CONTENT);
        let obs_cookie = obs_res.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split_once(';')
            .unwrap()
            .0
            .to_owned();

        // Owner cookie accesses owner and observer objects, with multi-line + malformed cookies.
        let owner_url = format!("{PREFIX}{}", owner_link.object);
        let obs_url = format!("{PREFIX}{}", obs_link.object);
        let retry_url = format!("{PREFIX}{}", retry_link.object);

        let multi = axum::http::Request::builder()
            .uri(&owner_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::COOKIE, "broken_no_equals; theme=dark")
            .header(header::COOKIE, format!("other=1; {owner_cookie}"))
            .body(Body::empty())
            .unwrap();
        let res = serve(State(state.clone()), multi).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()[header::CACHE_CONTROL],
            "private, max-age=604800, immutable"
        );
        let etag = res.headers()[header::ETAG].to_str().unwrap().to_owned();

        // Conditional GET returns 304 Not Modified.
        let cond = axum::http::Request::builder()
            .uri(&owner_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::COOKIE, owner_cookie.as_str())
            .header(header::IF_NONE_MATCH, etag.as_str())
            .body(Body::empty())
            .unwrap();
        let cond_res = serve(State(state.clone()), cond).await;
        assert_eq!(cond_res.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(cond_res.headers()[header::ETAG].to_str().unwrap(), etag);

        // Retry object is served with private, no-store.
        let retry_req = axum::http::Request::builder()
            .uri(&retry_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::COOKIE, owner_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        let retry_res = serve(State(state.clone()), retry_req).await;
        assert_eq!(retry_res.status(), StatusCode::OK);
        assert_eq!(
            retry_res.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );

        // Owner cookie can also read observer objects.
        let owner_reads_obs = axum::http::Request::builder()
            .uri(&obs_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::COOKIE, owner_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            serve(State(state.clone()), owner_reads_obs).await.status(),
            StatusCode::OK
        );

        // Observer cookie reads observer object, but is forbidden from owner object (404).
        let obs_reads_obs = axum::http::Request::builder()
            .uri(&obs_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::COOKIE, obs_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            serve(State(state.clone()), obs_reads_obs).await.status(),
            StatusCode::OK
        );
        let obs_reads_owner = axum::http::Request::builder()
            .uri(&owner_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::COOKIE, obs_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            serve(State(state.clone()), obs_reads_owner).await.status(),
            StatusCode::NOT_FOUND
        );

        // Duplicate, malformed, missing cookie, or cross-origin GET are rejected.
        for bad_cookie in [
            format!("{owner_cookie}; {owner_cookie}"),
            format!("ref_img; {owner_cookie}"),
            "ref_img=not_hex".to_owned(),
            "other=123".to_owned(),
        ] {
            let req = axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, bad_cookie.as_str())
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                serve(State(state.clone()), req).await.status(),
                StatusCode::NOT_FOUND
            );
        }
        let cross_get = axum::http::Request::builder()
            .uri(&owner_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::ORIGIN, "http://evil.example")
            .header(header::COOKIE, owner_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            serve(State(state.clone()), cross_get).await.status(),
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn cookie_reuse_role_switch_logout_and_closed_tunnel_bind() {
        let store = Arc::new(ImageStore::new());
        let state = test_app_state(store.clone());
        let encoded = STANDARD.encode(PNG_A);

        let owner_a = store
            .prepare_data(&pending(false, false, false), "image/png", &encoded, None)
            .unwrap();
        let owner_b = store
            .prepare_data(&pending(false, false, false), "image/png", &encoded, None)
            .unwrap();
        let obs_a = store
            .prepare_data(
                &pending(true, false, false),
                "image/png",
                &encoded,
                Some(ResourceVariant::ObserverV1),
            )
            .unwrap();

        let bind_req = |code: &str, cookie: Option<&str>| {
            let mut builder = axum::http::Request::builder()
                .method(Method::POST)
                .uri(format!("{PREFIX}bind"))
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(cookie) = cookie {
                builder = builder.header(header::COOKIE, cookie);
            }
            builder
                .body(Body::from(format!(r#"{{"bind":"{code}"}}"#)))
                .unwrap()
        };

        // Initial owner bind issues a cookie.
        let first = bind(State(state.clone()), bind_req(&owner_a.bind, None)).await;
        assert_eq!(first.status(), StatusCode::NO_CONTENT);
        let owner_cookie = first.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split_once(';')
            .unwrap()
            .0
            .to_owned();

        // Rebinding with the same (origin, role) reuses the exact same cookie value.
        let req = bind_req(&owner_b.bind, Some(&owner_cookie));
        let second = bind(State(state.clone()), req).await;
        assert_eq!(second.status(), StatusCode::NO_CONTENT);
        let reused_cookie = second.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split_once(';')
            .unwrap()
            .0
            .to_owned();
        assert_eq!(reused_cookie, owner_cookie);

        // Switching role (owner -> observer) revokes the old owner cookie and issues a new one.
        let req = bind_req(&obs_a.bind, Some(&owner_cookie));
        let switched = bind(State(state.clone()), req).await;
        assert_eq!(switched.status(), StatusCode::NO_CONTENT);
        let obs_cookie = switched.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split_once(';')
            .unwrap()
            .0
            .to_owned();
        assert_ne!(obs_cookie, owner_cookie);

        let owner_url = format!("{PREFIX}{}", owner_a.object);
        let obs_url = format!("{PREFIX}{}", obs_a.object);
        let get_req = |url: &str, cookie: &str| {
            axum::http::Request::builder()
                .uri(url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap()
        };
        let req = get_req(&owner_url, &owner_cookie);
        assert_eq!(
            serve(State(state.clone()), req).await.status(),
            StatusCode::NOT_FOUND
        );
        let req = get_req(&obs_url, &obs_cookie);
        assert_eq!(
            serve(State(state.clone()), req).await.status(),
            StatusCode::OK
        );

        // A bind code from a closed tunnel is rejected and cannot overwrite the active cookie.
        let closed_req = pending(false, false, false);
        let closed_token = closed_req.closed.clone();
        let stale_owner = store
            .prepare_data(&closed_req, "image/png", &encoded, None)
            .unwrap();
        closed_token.cancel();
        let req = bind_req(&stale_owner.bind, Some(&obs_cookie));
        assert_eq!(
            bind(State(state.clone()), req).await.status(),
            StatusCode::NOT_FOUND
        );
        let req = get_req(&obs_url, &obs_cookie);
        assert_eq!(
            serve(State(state.clone()), req).await.status(),
            StatusCode::OK
        );

        // Cross-origin logout is rejected without revoking the cookie.
        let cross_logout = axum::http::Request::builder()
            .method(Method::POST)
            .uri(format!("{PREFIX}logout"))
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::ORIGIN, "http://evil.example")
            .header(header::COOKIE, obs_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            logout(State(state.clone()), cross_logout).await.status(),
            StatusCode::NOT_FOUND
        );
        let req = get_req(&obs_url, &obs_cookie);
        assert_eq!(
            serve(State(state.clone()), req).await.status(),
            StatusCode::OK
        );

        // Same-origin POST /api/image/v1/logout revokes the server token and clears the Cookie.
        let logout_req = axum::http::Request::builder()
            .method(Method::POST)
            .uri(format!("{PREFIX}logout"))
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, obs_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        let logout_res = logout(State(state.clone()), logout_req).await;
        assert_eq!(logout_res.status(), StatusCode::NO_CONTENT);
        assert_eq!(logout_res.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            logout_res.headers()[header::SET_COOKIE],
            "ref_img=; Path=/api/image/v1/; HttpOnly; SameSite=Strict; Max-Age=0"
        );
        let req = get_req(&obs_url, &obs_cookie);
        assert_eq!(
            serve(State(state.clone()), req).await.status(),
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn export_get_enforces_fetch_metadata_roles_and_no_store() {
        let store = Arc::new(ImageStore::new());
        let state = test_app_state(store.clone());
        let encoded_a = STANDARD.encode(PNG_A);
        let encoded_b = STANDARD.encode(PNG_B);

        let owner_link = store
            .prepare_data(
                &pending(false, false, false),
                "image/png",
                &encoded_a,
                Some(ResourceVariant::OriginalV1),
            )
            .unwrap();
        let obs_link = store
            .prepare_data(
                &pending(true, false, false),
                "image/png",
                &encoded_b,
                Some(ResourceVariant::ObserverV1),
            )
            .unwrap();

        let bind_cookie = |bind_code: &str| {
            let state = state.clone();
            let body = format!(r#"{{"bind":"{bind_code}"}}"#);
            async move {
                let req = axum::http::Request::builder()
                    .method(Method::POST)
                    .uri(format!("{PREFIX}bind"))
                    .header(header::HOST, "127.0.0.1:8800")
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body))
                    .unwrap();
                let res = bind(State(state), req).await;
                assert_eq!(res.status(), StatusCode::NO_CONTENT);
                res.headers()[header::SET_COOKIE]
                    .to_str()
                    .unwrap()
                    .split_once(';')
                    .unwrap()
                    .0
                    .to_owned()
            }
        };

        let owner_cookie = bind_cookie(&owner_link.bind).await;
        let obs_cookie = bind_cookie(&obs_link.bind).await;
        let owner_url = format!("{PREFIX}{}", owner_link.object);
        let obs_url = format!("{PREFIX}{}", obs_link.object);

        let export_builder = |url: &str, cookie: &str| {
            axum::http::Request::builder()
                .uri(url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, cookie)
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "same-origin")
                .header("sec-fetch-dest", "empty")
        };

        // Normal GET keeps immutable caching, ETag, and 304 behavior.
        let normal_req = axum::http::Request::builder()
            .uri(&owner_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::COOKIE, owner_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        let res = serve(State(state.clone()), normal_req).await;
        assert_eq!(res.status(), StatusCode::OK);
        let etag = res.headers()[header::ETAG].to_str().unwrap().to_owned();
        let normal_bytes = to_bytes(res.into_body(), 1024).await.unwrap();
        assert_eq!(normal_bytes.as_ref(), PNG_A);

        // Explicit export GET returns identical full bytes with no-store and skips 304.
        let export_req = export_builder(&owner_url, &owner_cookie)
            .header(header::IF_NONE_MATCH, etag.as_str())
            .body(Body::empty())
            .unwrap();
        let export_res = serve(State(state.clone()), export_req).await;
        assert_eq!(export_res.status(), StatusCode::OK);
        let expected_len = PNG_A.len().to_string();
        let headers = export_res.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "image/png");
        assert_eq!(headers[header::CONTENT_LENGTH], expected_len.as_str());
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
        assert_eq!(headers[header::VARY], "Cookie");
        assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
        assert!(!headers.contains_key(header::ETAG));
        let export_bytes = to_bytes(export_res.into_body(), 1024).await.unwrap();
        assert_eq!(export_bytes, normal_bytes);

        // Matching Origin header is accepted on export GET.
        let with_origin = export_builder(&owner_url, &owner_cookie)
            .header(header::ORIGIN, ORIGIN)
            .body(Body::empty())
            .unwrap();
        let res = serve(State(state.clone()), with_origin).await;
        assert_eq!(res.status(), StatusCode::OK);

        // Role isolation: owner reads both; observer reads observer only, never owner.
        let req = export_builder(&obs_url, &owner_cookie)
            .body(Body::empty())
            .unwrap();
        let owner_obs = serve(State(state.clone()), req).await;
        assert_eq!(owner_obs.status(), StatusCode::OK);
        let owner_obs_bytes = to_bytes(owner_obs.into_body(), 1024).await.unwrap();
        assert_eq!(owner_obs_bytes.as_ref(), PNG_B);

        let req = export_builder(&obs_url, &obs_cookie)
            .body(Body::empty())
            .unwrap();
        let obs_self = serve(State(state.clone()), req).await;
        assert_eq!(obs_self.status(), StatusCode::OK);
        let obs_self_bytes = to_bytes(obs_self.into_body(), 1024).await.unwrap();
        assert_eq!(obs_self_bytes.as_ref(), PNG_B);

        let req = export_builder(&owner_url, &obs_cookie)
            .body(Body::empty())
            .unwrap();
        let res = serve(State(state.clone()), req).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        // Normal GET without the export header still rejects Sec-Fetch-Dest: empty.
        let plain_empty = axum::http::Request::builder()
            .uri(&owner_url)
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::COOKIE, owner_cookie.as_str())
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-mode", "same-origin")
            .header("sec-fetch-dest", "empty")
            .body(Body::empty())
            .unwrap();
        let res = serve(State(state.clone()), plain_empty).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        // Malformed, missing, duplicate, cross-site, Range, HEAD, or fallback headers fail.
        let bad_cases: Vec<Request> = vec![
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "0")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "same-origin")
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "no-cors")
                .header("sec-fetch-dest", "image")
                .body(Body::empty())
                .unwrap(),
            export_builder(&owner_url, &owner_cookie)
                .header(EXPORT_HEADER, "1")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-mode", "same-origin")
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "same-origin")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "cross-site")
                .header("sec-fetch-mode", "same-origin")
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "cors")
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
            export_builder(&owner_url, &owner_cookie)
                .header("sec-fetch-site", "same-origin")
                .body(Body::empty())
                .unwrap(),
            export_builder(&owner_url, &owner_cookie)
                .header("sec-fetch-mode", "same-origin")
                .body(Body::empty())
                .unwrap(),
            export_builder(&owner_url, &owner_cookie)
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
            export_builder(&owner_url, &owner_cookie)
                .header(header::ORIGIN, "http://evil.example")
                .body(Body::empty())
                .unwrap(),
            export_builder(&owner_url, &owner_cookie)
                .header(header::RANGE, "bytes=0-3")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .method(Method::HEAD)
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "same-origin")
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(format!("{owner_url}?x=1"))
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, owner_cookie.as_str())
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "same-origin")
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
            axum::http::Request::builder()
                .uri(&owner_url)
                .header(header::HOST, "127.0.0.1:8800")
                .header(EXPORT_HEADER, "1")
                .header("sec-fetch-site", "same-origin")
                .header("sec-fetch-mode", "same-origin")
                .header("sec-fetch-dest", "empty")
                .body(Body::empty())
                .unwrap(),
        ];
        for (idx, req) in bad_cases.into_iter().enumerate() {
            let status = serve(State(state.clone()), req).await.status();
            assert_eq!(status, StatusCode::NOT_FOUND, "case {idx} should fail");
        }

        // Export header is rejected on bind and logout endpoints.
        let bind_with_export = axum::http::Request::builder()
            .method(Method::POST)
            .uri(format!("{PREFIX}bind"))
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/json")
            .header(EXPORT_HEADER, "1")
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-mode", "same-origin")
            .header("sec-fetch-dest", "empty")
            .body(Body::from(format!(r#"{{"bind":"{}"}}"#, owner_link.bind)))
            .unwrap();
        let res = bind(State(state.clone()), bind_with_export).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        let logout_with_export = axum::http::Request::builder()
            .method(Method::POST)
            .uri(format!("{PREFIX}logout"))
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, owner_cookie.as_str())
            .header(EXPORT_HEADER, "1")
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-mode", "same-origin")
            .header("sec-fetch-dest", "empty")
            .body(Body::empty())
            .unwrap();
        let res = logout(State(state.clone()), logout_with_export).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        // Expired object is rejected on export GET.
        {
            let mut inner = store.inner.lock().unwrap();
            let obj = inner.objects.get_mut(&obs_link.object).unwrap();
            obj.expires = Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now);
        }
        let req = export_builder(&obs_url, &obs_cookie)
            .body(Body::empty())
            .unwrap();
        let res = serve(State(state.clone()), req).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        // Expired cookie is rejected on export GET.
        let fresh_obs = store
            .prepare_data(
                &pending(true, false, false),
                "image/png",
                &encoded_b,
                Some(ResourceVariant::ObserverV1),
            )
            .unwrap();
        let obs_token = obs_cookie.strip_prefix("ref_img=").unwrap();
        let obs_digest: [u8; 32] = Sha256::digest(obs_token).into();
        {
            let mut inner = store.inner.lock().unwrap();
            let entry = inner.cookies.get_mut(&obs_digest).unwrap();
            entry.expires = Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now);
        }
        let fresh_obs_url = format!("{PREFIX}{}", fresh_obs.object);
        let req = export_builder(&fresh_obs_url, &obs_cookie)
            .body(Body::empty())
            .unwrap();
        let res = serve(State(state.clone()), req).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        // After logout, export GET is rejected.
        let logout_req = axum::http::Request::builder()
            .method(Method::POST)
            .uri(format!("{PREFIX}logout"))
            .header(header::HOST, "127.0.0.1:8800")
            .header(header::ORIGIN, ORIGIN)
            .header(header::COOKIE, owner_cookie.as_str())
            .body(Body::empty())
            .unwrap();
        let res = logout(State(state.clone()), logout_req).await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);

        let req = export_builder(&owner_url, &owner_cookie)
            .body(Body::empty())
            .unwrap();
        let res = serve(State(state.clone()), req).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
}
