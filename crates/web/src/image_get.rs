//! Global shared LRU cache and Cookie-authenticated HTTP delivery for authorized chat images.

use std::collections::HashMap;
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
        self.codes.retain(|_, code| code.expires > now);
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
            max_objects,
            max_bytes,
        }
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
        if request.deadline <= Instant::now() {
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
        if request.deadline <= now {
            return Err(ImageError::Unbound);
        }
        let mut inner = self.inner.lock().unwrap();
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
                || inner.total_bytes + size > self.max_bytes
            {
                if !inner.evict_lru_object() {
                    return Err(ImageError::Busy);
                }
            }
            inner.total_bytes += size;
            inner.objects.insert(
                object.clone(),
                CachedObject {
                    bytes: Bytes::from(data),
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

    fn bind_code(&self, code: &str, origin: &str, now: Instant) -> Option<String> {
        let digest: [u8; 32] = Sha256::digest(code).into();
        let mut inner = self.inner.lock().unwrap();
        inner.prune(now);
        let entry = inner.codes.remove(&digest)?;
        if entry.expires <= now || !entry.origin.eq_ignore_ascii_case(origin) {
            return None;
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

fn address(req: &Request, tls: bool, bind: bool) -> Option<(&str, String)> {
    let uri = req.uri();
    if uri.query().is_some() || uri.authority().is_some() {
        return None;
    }
    let tail = uri.path().strip_prefix(PREFIX)?;
    if tail.contains('/') {
        return None;
    }
    let valid_tail = if bind { tail == "bind" } else { hex_id(tail) };
    if !valid_tail {
        return None;
    }
    let headers = req.headers();
    let host = single(headers, "host")?;
    if bind || headers.contains_key(header::ORIGIN) {
        let origin = single(headers, "origin")?;
        if !origin_matches_host(origin, host, tls) {
            return None;
        }
    }
    let allowed =
        |name, expected| !headers.contains_key(name) || single(headers, name) == Some(expected);
    if !allowed("sec-fetch-site", "same-origin")
        || !allowed("sec-fetch-dest", if bind { "empty" } else { "image" })
        || headers.contains_key(header::RANGE)
        || (headers.contains_key("sec-fetch-mode")
            && single(headers, "sec-fetch-mode")? == "navigate")
    {
        return None;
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

pub(crate) async fn bind(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let tls = state.hosts.tls();
    let Some((_, origin)) = address(&req, tls, true) else {
        return denied();
    };
    if req.method() != Method::POST
        || !single(req.headers(), "content-type").is_some_and(is_json_content_type)
        || req.headers().contains_key(header::CONTENT_ENCODING)
    {
        return denied();
    }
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
    let Some(value) = state.images.bind_code(&body.bind, &origin, Instant::now()) else {
        return denied();
    };
    let secure = if tls { "; Secure" } else { "" };
    let cookie = format!(
        "{COOKIE_NAME}={value}; Path={PREFIX}; HttpOnly; SameSite=Strict; Max-Age={}{secure}",
        COOKIE_TTL.as_secs()
    );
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

fn credential(headers: &HeaderMap) -> Option<[u8; 32]> {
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
            found = Some(Sha256::digest(value).into());
        }
    }
    found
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
    let Some((object, origin)) = address(&req, state.hosts.tls(), false) else {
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
    let mut response = if matches_etag(req.headers(), &etag) {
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
        HeaderValue::from_static(if stable {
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
    headers.insert(header::ETAG, etag.parse().unwrap());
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
        let cookie = store.bind_code(&a.bind, ORIGIN, now).unwrap();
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
}
