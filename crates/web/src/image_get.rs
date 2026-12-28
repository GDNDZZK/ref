//! Short leases for images already authorised by a live, authenticated upstream.
//! HTTP can bind a cookie and redeem a lease, never create or extend one.

use std::collections::HashMap;
use std::collections::hash_map::Entry as MapEntry;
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
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::guard::{constant_time_eq, origin_matches_host};
use crate::routes::AppState;
use crate::token::random_hex;
use crate::tunnel::PendingImage;

const PREFIX: &str = "/api/image/v1/";
const LEASE: Duration = Duration::from_secs(30);
const VERSION_TTL: Duration = Duration::from_secs(5 * 60);
const BIND_TTL: Duration = Duration::from_secs(10);
const COOKIE_TTL: Duration = Duration::from_secs(120);
const MIB: usize = 1024 * 1024;
const MAX_KEYS: usize = 512;
const MAX_CODES: usize = 256;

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
    scope: String,
    object: String,
    mime: &'static str,
    size: usize,
    ttl_ms: u64,
    bind: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Scope(String);

#[derive(Debug, PartialEq, Eq, Hash)]
struct Key {
    sid: String,
    image_id: String,
    mid: String,
    part: Option<usize>,
}

/// Removing the map entry retires this Arc identity forever, including for late
/// conversions. No per-session tombstones must survive to prevent ABA reuse.
#[derive(Clone, Debug)]
pub(crate) struct Generation {
    scope: Scope,
    key: Arc<Key>,
    order: u64,
}

struct Grant {
    object: String,
    etag: String,
    mime: &'static str,
    digest: [u8; 32],
    forget_at: Instant,
    lease: Option<(Bytes, Instant)>,
}

struct Entry {
    // Latest decision in request order. No version at that order means no grant.
    committed: u64,
    version: Option<Grant>,
    _slot: OwnedSemaphorePermit,
}

struct BindCode {
    key: Arc<Key>,
    order: u64,
    expires: Instant,
    _slot: OwnedSemaphorePermit,
}

struct Cookie {
    // Retain the independently generated value only for same-value renewals.
    value: String,
    digest: [u8; 32],
    expires: Instant,
}

struct Budget {
    objects: Arc<Semaphore>,
    bytes: Arc<Semaphore>,
}

impl Budget {
    fn new(objects: usize, bytes: usize) -> Self {
        Self {
            objects: Arc::new(Semaphore::new(objects)),
            bytes: Arc::new(Semaphore::new(bytes)),
        }
    }

    fn reserve(&self, size: usize) -> Result<[OwnedSemaphorePermit; 2], ImageError> {
        Ok([slot(&self.objects, 1)?, slot(&self.bytes, size)?])
    }
}

fn slot(pool: &Arc<Semaphore>, count: usize) -> Result<OwnedSemaphorePermit, ImageError> {
    pool.clone()
        .try_acquire_many_owned(count as u32)
        .map_err(|_| ImageError::Busy)
}

/// Reserve before decoding; Bytes::from_owner keeps both charges until even
/// the last fragment held by a slow HTTP client has been released.
struct ChargedBytes {
    data: Vec<u8>,
    _local: [OwnedSemaphorePermit; 2],
    _global: [OwnedSemaphorePermit; 2],
}

impl AsRef<[u8]> for ChargedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

struct Tunnel {
    origin: String,
    readonly: bool,
    order: u64,
    entries: HashMap<Arc<Key>, Entry>,
    objects: HashMap<String, Arc<Key>>,
    codes: HashMap<[u8; 32], BindCode>,
    cookie: Option<Cookie>,
    budget: Budget,
}

impl Tunnel {
    fn current(&self, generation: &Generation) -> bool {
        self.entries
            .get_key_value(&generation.key)
            .is_some_and(|(key, entry)| {
                Arc::ptr_eq(key, &generation.key)
                    && (generation.order > entry.committed
                        || (generation.order == entry.committed && entry.version.is_some()))
            })
    }

    fn prune(&mut self, now: Instant) {
        if self.cookie.as_ref().is_some_and(|c| c.expires <= now) {
            self.cookie = None;
        }
        self.codes.retain(|_, code| code.expires > now);
        self.entries.retain(|key, entry| {
            if let Some(version) = &mut entry.version {
                if version.forget_at <= now {
                    self.objects.remove(&version.object);
                    entry.version = None;
                } else if matches!(&version.lease, Some((_, until)) if *until <= now) {
                    version.lease = None;
                }
            }
            // A pending request owns a generation; failed requests leave no history.
            entry.version.is_some() || Arc::strong_count(key) > 1
        });
    }

    fn bind(&mut self, code: &str, origin: &str, now: Instant) -> Option<String> {
        if !self.origin.eq_ignore_ascii_case(origin) {
            return None;
        }
        let digest: [u8; 32] = Sha256::digest(code).into();
        if self.codes.remove(&digest)?.expires <= now {
            return None;
        }
        let expires = now + COOKIE_TTL;
        if let Some(cookie) = &mut self.cookie
            && cookie.expires > now
        {
            cookie.expires = expires;
            return Some(cookie.value.clone());
        }
        let value = random_hex();
        self.cookie = Some(Cookie {
            digest: Sha256::digest(&value).into(),
            value: value.clone(),
            expires,
        });
        Some(value)
    }

    fn redeem(
        &self,
        object: &str,
        origin: &str,
        digest: &[u8; 32],
        now: Instant,
    ) -> Option<(&Grant, &Bytes)> {
        let cookie = self.cookie.as_ref()?;
        if !self.origin.eq_ignore_ascii_case(origin)
            || cookie.expires <= now
            || !constant_time_eq(digest, &cookie.digest)
        {
            return None;
        }
        let key = self.objects.get(object)?;
        let grant = self.entries.get(key)?.version.as_ref()?;
        let (bytes, expires) = grant.lease.as_ref()?;
        (grant.object == object && *expires > now).then_some((grant, bytes))
    }
}

pub(crate) struct ImageStore {
    tunnels: Mutex<HashMap<String, Tunnel>>,
    budget: Budget,
    keys: Arc<Semaphore>,
    codes: Arc<Semaphore>,
}

impl ImageStore {
    pub(crate) fn new() -> Self {
        Self {
            tunnels: Mutex::new(HashMap::new()),
            budget: Budget::new(512, 256 * MIB),
            keys: Arc::new(Semaphore::new(4096)),
            codes: Arc::new(Semaphore::new(4096)),
        }
    }

    pub(crate) fn open(&self, origin: String, readonly: bool) -> Scope {
        let scope = Scope(random_hex());
        self.tunnels.lock().unwrap().insert(
            scope.0.clone(),
            Tunnel {
                origin,
                readonly,
                order: 0,
                entries: HashMap::new(),
                objects: HashMap::new(),
                codes: HashMap::new(),
                cookie: None,
                budget: Budget::new(128, 96 * MIB),
            },
        );
        scope
    }

    pub(crate) fn close(&self, scope: &Scope) {
        self.tunnels.lock().unwrap().remove(&scope.0);
    }

    pub(crate) fn invalidate(
        &self,
        scope: &Scope,
        sid: Option<&str>,
        mid: Option<&str>,
        part: Option<usize>,
    ) {
        self.invalidate_if(scope, |s, m, p| {
            sid.is_none_or(|id| id == s)
                && mid.is_none_or(|id| id == m)
                && part.is_none_or(|i| Some(i) == p)
        });
    }

    /// The predicate only looks up already projected ids; never parse under this lock.
    pub(crate) fn invalidate_if(
        &self,
        scope: &Scope,
        predicate: impl Fn(&str, &str, Option<usize>) -> bool,
    ) {
        let matches = |key: &Key| predicate(&key.sid, &key.mid, key.part);
        if let Some(tunnel) = self.tunnels.lock().unwrap().get_mut(&scope.0) {
            tunnel.entries.retain(|key, _| !matches(key));
            tunnel.objects.retain(|_, key| !matches(key));
            tunnel.codes.retain(|_, code| !matches(&code.key));
        }
    }

    fn prune(&self, now: Instant) {
        for tunnel in self.tunnels.lock().unwrap().values_mut() {
            tunnel.prune(now);
        }
    }

    pub(crate) async fn cleanup(self: Arc<Self>, shutdown: CancellationToken) {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => self.prune(Instant::now()),
            }
        }
        self.tunnels.lock().unwrap().clear();
    }

    pub(crate) fn generation(
        &self,
        scope: &Scope,
        sid: &str,
        image_id: &str,
        mid: &str,
        part: Option<usize>,
    ) -> Result<Generation, ImageError> {
        if sid.len() > 1024 || image_id.len() > 2048 || mid.len() > 1024 {
            return Err(ImageError::Limit);
        }
        let key = Key {
            sid: sid.into(),
            image_id: image_id.into(),
            mid: mid.into(),
            part,
        };
        let mut tunnels = self.tunnels.lock().unwrap();
        let tunnel = tunnels.get_mut(&scope.0).ok_or(ImageError::Unbound)?;
        let key = if let Some((key, _)) = tunnel.entries.get_key_value(&key) {
            key.clone()
        } else {
            tunnel.prune(Instant::now());
            if tunnel.entries.len() >= MAX_KEYS {
                return Err(ImageError::Busy);
            }
            let key = Arc::new(key);
            tunnel.entries.insert(
                key.clone(),
                Entry {
                    committed: 0,
                    version: None,
                    _slot: slot(&self.keys, 1)?,
                },
            );
            key
        };
        tunnel.order += 1;
        Ok(Generation {
            scope: scope.clone(),
            key,
            order: tunnel.order,
        })
    }

    pub(crate) fn current(&self, generation: &Generation) -> bool {
        self.tunnels
            .lock()
            .unwrap()
            .get(&generation.scope.0)
            .is_some_and(|t| t.current(generation))
    }

    /// Record an explicit upstream refusal without retiring newer in-flight requests.
    pub(crate) fn deny(&self, generation: &Generation) -> bool {
        let mut tunnels = self.tunnels.lock().unwrap();
        let Some(tunnel) = tunnels.get_mut(&generation.scope.0) else {
            return false;
        };
        let MapEntry::Occupied(entry) = tunnel.entries.entry(generation.key.clone()) else {
            return false;
        };
        if !Arc::ptr_eq(entry.key(), &generation.key) {
            return false;
        }
        // Even a late refusal retires older codes, not those of a newer grant.
        tunnel.codes.retain(|_, code| {
            code.order > generation.order || !Arc::ptr_eq(&code.key, &generation.key)
        });
        let entry = entry.into_mut();
        if generation.order <= entry.committed {
            return false;
        }
        entry.committed = generation.order;
        if let Some(grant) = entry.version.take() {
            tunnel.objects.remove(&grant.object);
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn prepare(
        &self,
        request: &PendingImage,
        image: ref_proto::ImageData,
    ) -> Result<Link, ImageError> {
        self.prepare_data(request, &image.mime, &image.data)
    }

    /// Called only on a permit-limited blocking worker. No decoding, hashing of
    /// image data, or async I/O while holding the registry lock.
    pub(crate) fn prepare_data(
        &self,
        request: &PendingImage,
        expected_mime: &str,
        encoded: &str,
    ) -> Result<Link, ImageError> {
        let generation = &request.generation;
        if request.scope.0 != generation.scope.0 || request.deadline <= Instant::now() {
            return Err(ImageError::Unbound);
        }
        let size = decoded_size(encoded, request.markdown)?;
        self.prune(Instant::now());
        let local = {
            let tunnels = self.tunnels.lock().unwrap();
            let tunnel = tunnels
                .get(&request.scope.0)
                .filter(|t| t.current(generation))
                .ok_or(ImageError::Unbound)?;
            if tunnel.readonly && request.markdown {
                return Err(ImageError::ReadOnly);
            }
            tunnel.budget.reserve(size)?
        };
        let global = self.budget.reserve(size)?;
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
        let digest: [u8; 32] = Sha256::digest(&data).into();
        let bytes = Bytes::from_owner(ChargedBytes {
            data,
            _local: local,
            _global: global,
        });
        let mut tunnels = self.tunnels.lock().unwrap();
        let now = Instant::now();
        let tunnel = tunnels
            .get_mut(&request.scope.0)
            .filter(|t| request.deadline > now && t.current(generation))
            .ok_or(ImageError::Unbound)?;
        tunnel.prune(now);
        if tunnel.codes.len() >= MAX_CODES {
            return Err(ImageError::Busy);
        }
        let code = BindCode {
            key: generation.key.clone(),
            order: generation.order,
            expires: now + BIND_TTL,
            _slot: slot(&self.codes, 1)?,
        };
        let entry = tunnel.entries.get_mut(&generation.key).unwrap();
        // A later request that committed first must never be rolled back.
        entry.committed = generation.order;
        if let Some(old) = &entry.version
            && (request.retry || old.digest != digest || old.mime != mime)
        {
            tunnel.objects.remove(&old.object);
            tunnel.codes.retain(|_, code| !Arc::ptr_eq(&code.key, &generation.key));
            entry.version = None;
        }
        let version = entry.version.get_or_insert_with(|| {
            let object = random_hex();
            tunnel.objects.insert(object.clone(), generation.key.clone());
            Grant {
                object,
                etag: format!("\"{}\"", random_hex()),
                mime,
                digest,
                forget_at: now + VERSION_TTL,
                lease: None,
            }
        });
        version.forget_at = now + VERSION_TTL;
        if let Some((_, expires)) = &mut version.lease {
            // Keep sharing the existing allocation with any concurrent readers.
            *expires = now + LEASE;
        } else {
            version.lease = Some((bytes, now + LEASE));
        }
        let bind = random_hex();
        tunnel.codes.insert(Sha256::digest(&bind).into(), code);
        Ok(Link {
            scope: request.scope.0.clone(),
            object: version.object.clone(),
            mime,
            size,
            ttl_ms: LEASE.as_millis() as u64,
            bind,
        })
    }
}

fn decoded_size(data: &str, markdown: bool) -> Result<usize, ImageError> {
    if data.len() > 64 * MIB {
        return Err(ImageError::Limit);
    }
    if data.is_empty() || !data.len().is_multiple_of(4) {
        return Err(ImageError::Invalid);
    }
    let padding = usize::from(data.ends_with('=')) + usize::from(data.ends_with("=="));
    let size = data.len() / 4 * 3 - padding;
    let limit = if markdown { 20 * MIB } else { 48 * MIB };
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
/// Includes 403/405, malformed paths and the static `bind` route's GET fallback.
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

fn address(req: &Request, tls: bool, bind: bool) -> Option<(&str, &str, String)> {
    let uri = req.uri();
    if uri.query().is_some() || uri.authority().is_some() {
        return None;
    }
    let (scope, object) = uri.path().strip_prefix(PREFIX)?.split_once('/')?;
    let valid_tail = if bind {
        object == "bind"
    } else {
        hex_id(object)
    };
    if !hex_id(scope) || !valid_tail {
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
    Some((scope, object, format!("{scheme}://{host}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    bind: String,
}

pub(crate) async fn bind(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let tls = state.hosts.tls();
    let Some((scope, _, origin)) = address(&req, tls, true) else {
        return denied();
    };
    if req.method() != Method::POST
        || !single(req.headers(), "content-type")
            .is_some_and(|s| s.eq_ignore_ascii_case("application/json"))
        || req.headers().contains_key(header::CONTENT_ENCODING)
    {
        return denied();
    }
    let scope = scope.to_owned();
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
    let cookie = state
        .images
        .tunnels
        .lock()
        .unwrap()
        .get_mut(&scope)
        .and_then(|t| t.bind(&body.bind, &origin, Instant::now()));
    let Some(value) = cookie else {
        return denied();
    };
    let secure = if tls { "; Secure" } else { "" };
    let cookie = format!(
        "ref_img_{scope}={value}; Path={PREFIX}{scope}/; HttpOnly; SameSite=Strict; Max-Age={}{secure}",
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

fn credential(headers: &HeaderMap, scope: &str) -> Option<[u8; 32]> {
    let mut found = None;
    for pair in single(headers, "cookie")?.split(';') {
        let (name, value) = pair.trim().split_once('=')?;
        if name.trim().starts_with("ref_img_") {
            if name.strip_prefix("ref_img_")? != scope || found.is_some() || !hex_id(value) {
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
    let Some((scope, object, origin)) = address(&req, state.hosts.tls(), false) else {
        return denied();
    };
    let Some(digest) = credential(req.headers(), scope) else {
        return denied();
    };
    let tunnels = state.images.tunnels.lock().unwrap();
    let Some((grant, bytes)) = tunnels
        .get(scope)
        .and_then(|t| t.redeem(object, &origin, &digest, Instant::now()))
    else {
        return denied();
    };
    let mut response = if matches_etag(req.headers(), &grant.etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut response = bytes.clone().into_response();
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(grant.mime));
        headers.insert(header::CONTENT_LENGTH, bytes.len().into());
        response
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache, must-revalidate"),
    );
    headers.insert(header::VARY, HeaderValue::from_static("Cookie"));
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(header::ETAG, grant.etag.parse().unwrap());
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_proto::ImageData;

    const ORIGIN: &str = "http://127.0.0.1:8800";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

    fn request(store: &ImageStore, scope: &Scope, part: usize) -> PendingImage {
        image_request(store, scope, part, None)
    }

    fn image_request(
        store: &ImageStore,
        scope: &Scope,
        part: usize,
        digest: Option<&str>,
    ) -> PendingImage {
        let image = match digest {
            Some(digest) => format!("mid:m{part}:{digest}"),
            None => format!("mid:{part}:0"),
        };
        PendingImage {
            id: 1,
            scope: scope.clone(),
            generation: store
                .generation(scope, "sid", &image, "mid", Some(part))
                .unwrap(),
            markdown: digest.is_some(),
            retry: false,
            deadline: Instant::now() + Duration::from_secs(60),
        }
    }

    fn png() -> ImageData {
        ImageData::new("image/png", STANDARD.encode(PNG))
    }

    #[test]
    fn decoded_reservation_rolls_back() {
        let store = ImageStore {
            budget: Budget::new(1, PNG.len()),
            ..ImageStore::new()
        };
        let scope = store.open(ORIGIN.into(), false);
        let req = request(&store, &scope, 0);
        let full = slot(&store.budget.bytes, PNG.len()).unwrap();
        assert!(matches!(store.prepare(&req, png()), Err(ImageError::Busy)));
        drop(full);
        for data in ["iVBORw0KGgp=", "AAAAAAAAAAA="] {
            assert!(matches!(
                store.prepare_data(&req, "image/png", data),
                Err(ImageError::Invalid)
            ));
            assert_eq!(store.budget.objects.available_permits(), 1);
            assert_eq!(store.budget.bytes.available_permits(), PNG.len());
            let tunnels = store.tunnels.lock().unwrap();
            let local = &tunnels[&scope.0].budget;
            assert_eq!(local.objects.available_permits(), 128);
            assert_eq!(local.bytes.available_permits(), 96 * MIB);
        }
        let mut encoded = "A".repeat((20 * MIB).div_ceil(3) * 4 - 1);
        encoded.push('=');
        assert_eq!(decoded_size(&encoded, true).unwrap(), 20 * MIB);
        encoded.pop();
        encoded.push('A');
        assert!(matches!(decoded_size(&encoded, true), Err(ImageError::Limit)));
        drop(encoded);
        let mut encoded = "A".repeat(64 * MIB);
        assert_eq!(decoded_size(&encoded, false).unwrap(), 48 * MIB);
        encoded.push_str("AA==");
        assert!(matches!(decoded_size(&encoded, false), Err(ImageError::Limit)));
    }

    #[test]
    fn expiry_is_checked_without_waiting_for_cleanup_or_renewing_on_get() {
        let store = ImageStore::new();
        let scope = store.open(ORIGIN.into(), false);
        let issue = || store.prepare(&request(&store, &scope, 0), png()).unwrap();
        let first = issue();
        let unused = issue();
        let tag = {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            let now = Instant::now();
            let value = t.bind(&first.bind, ORIGIN, now).unwrap();
            let digest = Sha256::digest(value).into();
            assert!(t.bind(&first.bind, ORIGIN, now).is_none());
            assert!(t.bind(&unused.bind, ORIGIN, now + BIND_TTL).is_none());
            let (grant, _) = t.redeem(&first.object, ORIGIN, &digest, now).unwrap();
            let tag = grant.etag.clone();
            assert!(
                t.redeem(&first.object, ORIGIN, &digest, now + LEASE)
                    .is_none()
            );
            t.prune(now + LEASE);
            assert!(t.redeem(&first.object, ORIGIN, &digest, now).is_none());
            tag
        };
        // Only a fresh successful RPC can revive the byte-free version index.
        let renewed = issue();
        assert_eq!(renewed.object, first.object);
        {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            let now = Instant::now();
            let old = t.cookie.as_mut().unwrap();
            let digest = old.digest;
            old.expires = now;
            assert!(t.redeem(&renewed.object, ORIGIN, &digest, now).is_none());
            let refreshed = t.bind(&renewed.bind, ORIGIN, now).unwrap();
            let new_digest = Sha256::digest(refreshed).into();
            assert_ne!(digest, new_digest);
            assert!(t.redeem(&renewed.object, ORIGIN, &digest, now).is_none());
            let (grant, _) = t.redeem(&renewed.object, ORIGIN, &new_digest, now).unwrap();
            assert_eq!(grant.etag, tag);
        }
        store.prune(Instant::now() + VERSION_TTL);
        assert_ne!(issue().object, first.object);
    }

    #[test]
    fn late_or_out_of_order_work_cannot_revive_a_generation() {
        let store = ImageStore::new();
        let scope = store.open(ORIGIN.into(), false);
        let digest = "a".repeat(64);
        let next = || image_request(&store, &scope, 0, Some(&digest));
        let other_part = image_request(&store, &scope, 1, Some(&digest));
        let other_digest = image_request(&store, &scope, 0, Some(&"b".repeat(64)));
        store.prepare(&other_part, png()).unwrap();
        store.prepare(&other_digest, png()).unwrap();

        // A newer success wins even if the older response is a refusal.
        let older = next();
        let newer = next();
        let link = store.prepare(&newer, png()).unwrap();
        assert!(!store.deny(&older.generation));
        assert!(store.current(&newer.generation));
        assert!(matches!(
            store.prepare(&older, png()),
            Err(ImageError::Unbound)
        ));

        // A refusal retires committed and in-flight work through its own order.
        let late = next();
        let denied = next();
        let pending = next();
        assert!(store.deny(&denied.generation));
        assert!(!store.deny(&denied.generation));
        store.prune(Instant::now());
        {
            let mut tunnels = store.tunnels.lock().unwrap();
            let tunnel = tunnels.get_mut(&scope.0).unwrap();
            assert!(!tunnel.objects.contains_key(&link.object));
            assert!(tunnel.bind(&link.bind, ORIGIN, Instant::now()).is_none());
        }
        for stale in [&newer, &late, &denied] {
            assert!(!store.current(&stale.generation));
            assert!(matches!(store.prepare(stale, png()), Err(ImageError::Unbound)));
        }
        assert!(store.current(&other_part.generation));
        assert!(store.current(&other_digest.generation));
        assert!(store.current(&pending.generation));
        let fresh = store.prepare(&pending, png()).unwrap();
        assert_ne!(fresh.object, link.object);
        assert!(!store.deny(&denied.generation));
        assert!(store.current(&pending.generation));

        // Before the replacement's first commit, only Arc identity distinguishes it.
        let retired = next();
        store.invalidate(&scope, Some("sid"), Some("mid"), Some(0));
        assert!(!store.deny(&retired.generation));
        let again = next();
        assert!(!store.deny(&retired.generation));
        assert!(!store.current(&retired.generation));
        assert!(!store.current(&other_digest.generation));
        assert!(store.current(&other_part.generation));
        assert_ne!(store.prepare(&again, png()).unwrap().object, fresh.object);
        store.close(&scope);
        assert!(!store.deny(&again.generation));
        assert!(!store.current(&again.generation));
        assert!(!store.current(&other_part.generation));
    }

    #[test]
    fn outstanding_http_bytes_remain_charged_after_scope_close() {
        let store = ImageStore {
            budget: Budget::new(1, PNG.len()),
            ..ImageStore::new()
        };
        let scope = store.open(ORIGIN.into(), false);
        let first = store.prepare(&request(&store, &scope, 0), png()).unwrap();
        let slow_reader = {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            let now = Instant::now();
            let value = t.bind(&first.bind, ORIGIN, now).unwrap();
            let digest = Sha256::digest(value).into();
            t.redeem(&first.object, ORIGIN, &digest, now)
                .unwrap()
                .1
                .clone()
        };
        store.close(&scope);
        let next = store.open(ORIGIN.into(), false);
        let req = request(&store, &next, 0);
        assert!(matches!(store.prepare(&req, png()), Err(ImageError::Busy)));
        assert_eq!(store.budget.bytes.available_permits(), 0);
        drop(slow_reader);
        assert!(store.prepare(&req, png()).is_ok());
    }

    #[test]
    fn reject_forged_types_noncanonical_base64_and_over_budget_images() {
        let store = ImageStore::new();
        let scope = store.open(ORIGIN.into(), false);
        for image in [
            ImageData::new("image/jpeg", STANDARD.encode(PNG)),
            ImageData::new("image/svg+xml", STANDARD.encode("<svg/>")),
            ImageData::new("image/png", STANDARD.encode("<html>")),
            ImageData::new("image/png", "iVBORw0KGgo"),
            ImageData::new("image/png", "iVBORw0KGgp="), // non-zero trailing bits
        ] {
            assert!(matches!(
                store.prepare(&request(&store, &scope, 0), image),
                Err(ImageError::Invalid)
            ));
        }
        for (mime, magic) in [
            ("image/gif", b"GIF89a".as_slice()),
            ("image/jpeg", b"\xff\xd8\xff".as_slice()),
            ("image/webp", b"RIFF\0\0\0\0WEBP".as_slice()),
        ] {
            let image = ImageData::new(mime, STANDARD.encode(magic));
            let link = store.prepare(&request(&store, &scope, 0), image).unwrap();
            assert_eq!(link.mime, mime);
        }
        let encoded = "A".repeat((20 * MIB).div_ceil(3) * 4);
        assert!(matches!(
            decoded_size(&encoded, true),
            Err(ImageError::Limit)
        ));
        assert!(decoded_size(&encoded, false).is_ok());
    }
}
