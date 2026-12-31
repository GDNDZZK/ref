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
use hmac::{Hmac, Mac};
use image::ImageFormat;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::channel::to_hex;
use crate::guard::{constant_time_eq, origin_matches_host};
use crate::routes::AppState;
use crate::token::{random_bytes, random_hex};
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

#[derive(Clone, Copy, PartialEq, Eq)]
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

fn resource_ids(
    key: &[u8; 32],
    variant: ResourceVariant,
    mime: &str,
    digest: &[u8; 32],
) -> (String, String) {
    let id = |domain: &[u8]| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts 32-byte keys");
        mac.update(domain);
        mac.update(variant.label().as_bytes());
        mac.update(b"\0");
        mac.update(mime.as_bytes());
        mac.update(b"\0");
        mac.update(digest);
        to_hex(&mac.finalize().into_bytes())
    };
    let object = id(b"ref-img/object/v1\0");
    let tag = id(b"ref-img/etag/v1\0");
    (object, format!("\"{tag}\""))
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
    resource: Option<ResourceVariant>,
    stable: bool,
    forget_at: Instant,
    lease: Option<(Bytes, Instant)>,
}

impl Grant {
    fn same_representation(&self, other: &Self) -> bool {
        self.resource == other.resource
            && self.stable == other.stable
            && self.mime == other.mime
            && self.digest == other.digest
    }
}

struct Entry {
    // Latest decision in request order. No version at that order means no grant.
    committed: u64,
    resource_denied_through: u64,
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
    cache_key: [u8; 32],
    order: u64,
    entries: HashMap<Arc<Key>, Entry>,
    objects: HashMap<String, Vec<Arc<Key>>>,
    codes: HashMap<[u8; 32], BindCode>,
    cookie: Option<Cookie>,
    budget: Budget,
}

fn retain_members(members: &mut Vec<Arc<Key>>, keep: impl Fn(&Arc<Key>) -> bool) -> bool {
    members.retain(keep);
    if members.is_empty() {
        return false;
    }
    if members.capacity() > 4 * members.len() {
        members.shrink_to_fit();
    }
    true
}

fn unlink(objects: &mut HashMap<String, Vec<Arc<Key>>>, object: &str, key: &Arc<Key>) {
    if let Some(members) = objects.get_mut(object)
        && !retain_members(members, |member| !Arc::ptr_eq(member, key))
    {
        objects.remove(object);
    }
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
                    unlink(&mut self.objects, &version.object, key);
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

    fn member(&self, object: &str, key: &Arc<Key>) -> Option<&Grant> {
        let (current, entry) = self.entries.get_key_value(key)?;
        let grant = entry.version.as_ref()?;
        (Arc::ptr_eq(current, key) && grant.object == object).then_some(grant)
    }

    fn check_object(&self, candidate: &Grant) -> Result<(), ImageError> {
        let Some(members) = self.objects.get(&candidate.object) else {
            return Ok(());
        };
        // All members joined under this lock with the same representation.
        let existing = members
            .first()
            .and_then(|key| self.member(&candidate.object, key));
        let compatible = existing.is_some_and(|old| {
            candidate.stable && old.same_representation(candidate) && old.etag == candidate.etag
        });
        if !compatible {
            return Err(ImageError::Invalid);
        }
        Ok(())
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
        self.objects.get(object)?.iter().find_map(|key| {
            let grant = self.member(object, key)?;
            if grant
                .resource
                .is_some_and(|variant| !variant.allows(self.readonly))
            {
                return None;
            }
            let (bytes, expires) = grant.lease.as_ref()?;
            (*expires > now).then_some((grant, bytes))
        })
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
                cache_key: random_bytes::<32>(),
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
            tunnel
                .objects
                .retain(|_, members| retain_members(members, |key| !matches(key)));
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
                    resource_denied_through: 0,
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
            unlink(&mut tunnel.objects, &grant.object, &generation.key);
        }
        true
    }

    /// An uncoded upstream failure can mean a lost attachment, even before
    /// the first conversion commits. It says nothing about unmarked images.
    pub(crate) fn deny_resource(&self, generation: &Generation) {
        let mut tunnels = self.tunnels.lock().unwrap();
        let Some(tunnel) = tunnels.get_mut(&generation.scope.0) else {
            return;
        };
        let MapEntry::Occupied(entry) = tunnel.entries.entry(generation.key.clone()) else {
            return;
        };
        if !Arc::ptr_eq(entry.key(), &generation.key) {
            return;
        }
        let entry = entry.into_mut();
        entry.resource_denied_through = entry.resource_denied_through.max(generation.order);
        let Some(grant) = entry.version.as_ref().filter(|v| v.resource.is_some()) else {
            return;
        };
        tunnel.codes.retain(|_, code| {
            code.order > generation.order || !Arc::ptr_eq(&code.key, &generation.key)
        });
        if entry.committed <= generation.order {
            unlink(&mut tunnel.objects, &grant.object, &generation.key);
            entry.version = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn prepare(
        &self,
        request: &PendingImage,
        image: ref_proto::ImageData,
    ) -> Result<Link, ImageError> {
        self.prepare_data(request, &image.mime, &image.data, None)
    }

    /// Called only on a permit-limited blocking worker. No decoding, hashing of
    /// image data, or async I/O while holding the registry lock.
    pub(crate) fn prepare_data(
        &self,
        request: &PendingImage,
        expected_mime: &str,
        encoded: &str,
        resource: Option<ResourceVariant>,
    ) -> Result<Link, ImageError> {
        let generation = &request.generation;
        if request.scope.0 != generation.scope.0 || request.deadline <= Instant::now() {
            return Err(ImageError::Unbound);
        }
        if resource.is_some() {
            let slot = ref_proto::parse_image_id(&generation.key.image_id);
            if request.markdown || !matches!(slot, Some((_, _, 0))) {
                return Err(ImageError::Invalid);
            }
        }
        let size = decoded_size(encoded, request.markdown || resource.is_some())?;
        self.prune(Instant::now());
        let (local, cache_key) = {
            let tunnels = self.tunnels.lock().unwrap();
            let tunnel = tunnels
                .get(&request.scope.0)
                .filter(|t| t.current(generation))
                .ok_or(ImageError::Unbound)?;
            if (tunnel.readonly && request.markdown)
                || resource.is_some_and(|variant| !variant.allows(tunnel.readonly))
            {
                return Err(ImageError::ReadOnly);
            }
            (tunnel.budget.reserve(size)?, tunnel.cache_key)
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
        let stable_variant = resource.filter(|_| !request.retry);
        let (object, etag) = match stable_variant {
            Some(variant) => resource_ids(&cache_key, variant, mime, &digest),
            None => (random_hex(), format!("\"{}\"", random_hex())),
        };
        let bind = random_hex();
        let bind_digest = Sha256::digest(&bind).into();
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
        let entry = &tunnel.entries[&generation.key];
        if resource.is_some() && generation.order <= entry.resource_denied_through {
            return Err(ImageError::Unbound);
        }
        if tunnel.codes.len() >= MAX_CODES || tunnel.codes.contains_key(&bind_digest) {
            return Err(ImageError::Busy);
        }
        let candidate = Grant {
            object,
            etag,
            mime,
            digest,
            resource,
            stable: stable_variant.is_some(),
            forget_at: now + VERSION_TTL,
            lease: None,
        };
        let renew = !request.retry
            && entry
                .version
                .as_ref()
                .is_some_and(|old| old.same_representation(&candidate));
        if !renew {
            tunnel.check_object(&candidate)?;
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
        if !renew && let Some(old) = entry.version.take() {
            unlink(&mut tunnel.objects, &old.object, &generation.key);
            tunnel
                .codes
                .retain(|_, code| !Arc::ptr_eq(&code.key, &generation.key));
        }
        let version = entry.version.get_or_insert_with(|| {
            tunnel
                .objects
                .entry(candidate.object.clone())
                .or_default()
                .push(generation.key.clone());
            candidate
        });
        version.forget_at = now + VERSION_TTL;
        if let Some((_, expires)) = &mut version.lease {
            // Keep sharing the existing allocation with any concurrent readers.
            *expires = now + LEASE;
        } else {
            version.lease = Some((bytes, now + LEASE));
        }
        tunnel.codes.insert(bind_digest, code);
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
        HeaderValue::from_static(if grant.stable && grant.resource.is_some() {
            "private, max-age=604800, immutable"
        } else {
            "private, no-cache, must-revalidate"
        }),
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
                store.prepare_data(&req, "image/png", data, None),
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
        assert!(matches!(
            decoded_size(&encoded, true),
            Err(ImageError::Limit)
        ));
        assert!(matches!(
            store.prepare_data(
                &req,
                "image/png",
                &encoded,
                Some(ResourceVariant::OriginalV1)
            ),
            Err(ImageError::Limit)
        ));
        drop(encoded);
        let mut encoded = "A".repeat(64 * MIB);
        assert_eq!(decoded_size(&encoded, false).unwrap(), 48 * MIB);
        encoded.push_str("AA==");
        assert!(matches!(
            decoded_size(&encoded, false),
            Err(ImageError::Limit)
        ));
    }

    fn available(budget: &Budget) -> (usize, usize) {
        (
            budget.objects.available_permits(),
            budget.bytes.available_permits(),
        )
    }

    fn rolled_back(store: &ImageStore, req: &PendingImage, image: ImageData, error: ImageError) {
        let balance = || {
            let tunnels = store.tunnels.lock().unwrap();
            let t = &tunnels[&req.scope.0];
            (
                available(&t.budget),
                available(&store.budget),
                (t.entries.len(), t.codes.len(), t.objects.len()),
                (
                    store.keys.available_permits(),
                    store.codes.available_permits(),
                ),
            )
        };
        let before = balance();
        assert_eq!(
            store.prepare(req, image).err().unwrap().code(),
            error.code()
        );
        assert_eq!(balance(), before);
    }

    fn key_capacity() {
        let store = ImageStore::new();
        let spare = store.open(ORIGIN.into(), false);
        let mut held = Vec::new();
        let extra = |scope: &Scope| store.generation(scope, "sid", "mid:512:0", "mid", Some(512));
        for i in 1..=8 {
            let scope = store.open(ORIGIN.into(), false);
            held.extend((0..512).map(|part| request(&store, &scope, part)));
            assert_eq!(store.keys.available_permits(), 4096 - i * 512);
            assert!(matches!(extra(&scope), Err(ImageError::Busy)));
            let same = request(&store, &scope, 0);
            assert!(store.current(&same.generation));
        }
        assert!(matches!(extra(&spare), Err(ImageError::Busy)));
        store.invalidate(&held[0].scope, None, None, Some(0));
        assert!(!store.current(&held[0].generation));
        assert_eq!(store.keys.available_permits(), 1);
        let last = extra(&spare).unwrap();
        assert_eq!(store.keys.available_permits(), 0);
        drop((held, last));
        store.prune(Instant::now());
        assert_eq!(store.keys.available_permits(), 4096);
    }

    fn code_capacity() {
        let store = ImageStore::new();
        // A spare store scope isolates the global check from the per-scope cap.
        let spare = store.open(ORIGIN.into(), false);
        let next = request(&store, &spare, 0);
        let mut scopes = Vec::new();
        for i in 1..=16 {
            let scope = store.open(ORIGIN.into(), false);
            let issue = || store.prepare(&request(&store, &scope, 0), png()).unwrap();
            let first = issue();
            for _ in 1..256 {
                assert!(issue().object == first.object);
            }
            assert_eq!(store.codes.available_permits(), 4096 - i * 256);
            let mut retry = request(&store, &scope, 0);
            retry.retry = true;
            rolled_back(&store, &retry, png(), ImageError::Busy);
            let tunnels = store.tunnels.lock().unwrap();
            let t = &tunnels[&scope.0];
            assert!(t.objects.contains_key(&first.object));
            assert!(t.entries[&retry.generation.key].committed < retry.generation.order);
            assert_eq!(available(&t.budget), (127, 96 * MIB - PNG.len()));
            scopes.push((scope, first));
        }
        rolled_back(&store, &next, png(), ImageError::Busy);
        let (scope, first) = &scopes[0];
        {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            assert!(t.bind(&first.bind, ORIGIN, Instant::now()).is_some());
        }
        assert_eq!(store.codes.available_permits(), 1);
        store.prepare(&next, png()).unwrap();
        assert_eq!(store.codes.available_permits(), 0);
        for (scope, _) in scopes {
            store.close(&scope);
        }
        store.close(&spare);
        assert_eq!(store.codes.available_permits(), 4096);
        assert_eq!(store.keys.available_permits(), 4096);
        assert_eq!(available(&store.budget), (512, 256 * MIB));
    }

    fn object_capacity() {
        let store = ImageStore::new();
        let spare = store.open(ORIGIN.into(), false);
        let mut scopes = Vec::new();
        for i in 1..=4 {
            let scope = store.open(ORIGIN.into(), false);
            for part in 0..128 {
                store
                    .prepare(&request(&store, &scope, part), png())
                    .unwrap();
            }
            rolled_back(
                &store,
                &request(&store, &scope, 128),
                png(),
                ImageError::Busy,
            );
            store.prune(Instant::now());
            let local = available(&store.tunnels.lock().unwrap()[&scope.0].budget);
            assert_eq!(local, (0, 96 * MIB - 128 * PNG.len()));
            assert_eq!(
                available(&store.budget),
                (512 - i * 128, 256 * MIB - i * 128 * PNG.len())
            );
            scopes.push(scope);
        }
        let first = &scopes[0];
        let target = request(&store, first, 0);
        let bytes = {
            let tunnels = store.tunnels.lock().unwrap();
            let t = &tunnels[&first.0];
            let grant = t.entries[&target.generation.key].version.as_ref().unwrap();
            grant.lease.as_ref().unwrap().0.clone()
        };
        let fragment = bytes.slice(1..);
        let next = request(&store, &spare, 0);
        rolled_back(&store, &next, png(), ImageError::Busy);
        store.invalidate(first, None, None, Some(0));
        drop(bytes);
        let local = || available(&store.tunnels.lock().unwrap()[&first.0].budget);
        assert_eq!(local(), (0, 96 * MIB - 128 * PNG.len()));
        rolled_back(&store, &next, png(), ImageError::Busy);
        drop(fragment);
        assert_eq!(local(), (1, 96 * MIB - 127 * PNG.len()));
        assert_eq!(available(&store.budget), (1, 256 * MIB - 511 * PNG.len()));
        store.prepare(&next, png()).unwrap();
        assert_eq!(available(&store.budget), (0, 256 * MIB - 512 * PNG.len()));
        for scope in scopes {
            store.close(&scope);
        }
        store.close(&spare);
        assert_eq!(available(&store.budget), (512, 256 * MIB));
    }

    fn byte_capacity() {
        let store = ImageStore::new();
        let spare = store.open(ORIGIN.into(), false);
        let mut charges = Vec::new();
        let mut scopes = Vec::new();
        // Exercise real permit counts, not 256 MiB of concurrent decoded buffers.
        for mib in [96, 96, 64] {
            let scope = store.open(ORIGIN.into(), false);
            let req = request(&store, &scope, 0);
            for size in [48 * MIB, (mib - 48) * MIB - PNG.len()] {
                let local = store.tunnels.lock().unwrap()[&scope.0]
                    .budget
                    .reserve(size)
                    .unwrap();
                charges.push((local, store.budget.reserve(size).unwrap()));
            }
            let pool = if mib == 96 {
                store.tunnels.lock().unwrap()[&scope.0].budget.bytes.clone()
            } else {
                store.budget.bytes.clone()
            };
            assert_eq!(pool.available_permits(), PNG.len());
            let one = slot(&pool, 1).unwrap();
            rolled_back(&store, &req, png(), ImageError::Busy);
            drop(one);
            let bad = ImageData::new("image/jpeg", STANDARD.encode(PNG));
            rolled_back(&store, &req, bad, ImageError::Invalid);
            store.prepare(&req, png()).unwrap();
            assert_eq!(pool.available_permits(), 0);
            assert!(matches!(slot(&pool, 1), Err(ImageError::Busy)));
            scopes.push(scope);
        }
        let mut next = request(&store, &spare, 0);
        rolled_back(&store, &next, png(), ImageError::Busy);
        drop(charges);
        let remaining = (512 - scopes.len(), 256 * MIB - scopes.len() * PNG.len());
        assert_eq!(available(&store.budget), remaining);
        next.deadline = Instant::now();
        rolled_back(&store, &next, png(), ImageError::Unbound);
        let next = request(&store, &spare, 0);
        store.invalidate(&spare, None, None, None);
        rolled_back(&store, &next, png(), ImageError::Unbound);
        let next = request(&store, &spare, 0);
        store.prepare(&next, png()).unwrap();
        let late = request(&store, &spare, 1);
        store.close(&spare);
        assert!(matches!(
            store.prepare(&late, png()),
            Err(ImageError::Unbound)
        ));
        assert_eq!(available(&store.budget), remaining);
        for scope in scopes {
            store.close(&scope);
        }
        assert_eq!(available(&store.budget), (512, 256 * MIB));
    }

    fn grant<'a>(t: &'a Tunnel, link: &Link) -> &'a Grant {
        let members = &t.objects[&link.object];
        assert_eq!(members.len(), 1);
        t.entries[&members[0]].version.as_ref().unwrap()
    }

    fn resource_variants() {
        use ResourceVariant::{ObserverV1, OriginalV1};

        let store = ImageStore::new();
        let full = store.open(ORIGIN.into(), false);
        let observer = store.open(ORIGIN.into(), true);
        let key = [7; 32];
        for tunnel in store.tunnels.lock().unwrap().values_mut() {
            tunnel.cache_key = key;
        }
        let issue = |request: &PendingImage, variant| {
            store.prepare_data(request, "image/png", &png().data, Some(variant))
        };
        let original = request(&store, &full, 0);
        let copy = request(&store, &observer, 0);
        assert!(matches!(
            issue(&original, ObserverV1),
            Err(ImageError::ReadOnly)
        ));
        assert!(matches!(
            issue(&copy, OriginalV1),
            Err(ImageError::ReadOnly)
        ));
        let md = image_request(&store, &full, 0, Some(&"a".repeat(64)));
        assert!(matches!(issue(&md, OriginalV1), Err(ImageError::Invalid)));
        for (id, part) in [("mid:g:0", None), ("mid:0:1", Some(0))] {
            let mut wrong = request(&store, &full, 0);
            wrong.generation = store.generation(&full, "sid", id, "mid", part).unwrap();
            assert!(matches!(
                issue(&wrong, OriginalV1),
                Err(ImageError::Invalid)
            ));
        }

        let a = issue(&original, OriginalV1).unwrap();
        let b = issue(&copy, ObserverV1).unwrap();
        let other = store.open(ORIGIN.into(), false);
        let c = issue(&request(&store, &other, 0), OriginalV1).unwrap();
        let tunnels = store.tunnels.lock().unwrap();
        let a = grant(&tunnels[&full.0], &a);
        let b = grant(&tunnels[&observer.0], &b);
        let c = grant(&tunnels[&other.0], &c);
        assert!(a.stable && b.stable && c.stable);
        assert!(a.object != b.object && a.etag != b.etag);
        assert!(a.object != c.object && a.etag != c.etag);
        let expected = |prefix: &[u8]| {
            let mut mac = Hmac::<Sha256>::new_from_slice(&key).unwrap();
            mac.update(prefix);
            mac.update(&Sha256::digest(PNG));
            to_hex(&mac.finalize().into_bytes())
        };
        assert!(a.object == expected(b"ref-img/object/v1\0original-v1\0image/png\0"));
        let tag = expected(b"ref-img/etag/v1\0original-v1\0image/png\0");
        assert!(a.etag == format!("\"{tag}\""));
    }

    #[test]
    fn resource_lease_edges() {
        resource_variants();
        let store = ImageStore::new();
        let scope = store.open(ORIGIN.into(), false);
        let next = |sid: &str| PendingImage {
            id: 1,
            scope: scope.clone(),
            generation: store
                .generation(&scope, sid, "mid:0:0", "mid", Some(0))
                .unwrap(),
            markdown: false,
            retry: false,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        let issue = |req: &PendingImage| {
            store.prepare_data(
                req,
                "image/png",
                &png().data,
                Some(ResourceVariant::OriginalV1),
            )
        };
        let first = issue(&next("a")).unwrap();
        let a = issue(&next("a")).unwrap();
        let b = issue(&next("b")).unwrap();
        assert!(first.object == a.object && a.object == b.object && a.bind != b.bind);
        let tag = {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            let now = Instant::now();
            let cookie = Sha256::digest(t.bind(&first.bind, ORIGIN, now).unwrap()).into();
            assert_eq!(t.objects[&a.object].len(), 2);
            assert_eq!(available(&t.budget), (126, 96 * MIB - 2 * PNG.len()));
            // Move the second approval one second later on a synthetic timeline.
            let tick = Duration::from_nanos(1);
            let gap = Duration::from_secs(1);
            let members = &t.objects[&a.object];
            for (key, start) in members.iter().zip([now, now + gap]) {
                let grant = t.entries.get_mut(key).unwrap().version.as_mut().unwrap();
                grant.lease.as_mut().unwrap().1 = start + LEASE;
                grant.forget_at = start + VERSION_TTL;
            }
            let left = t.member(&a.object, &members[0]).unwrap();
            let right = t.member(&b.object, &members[1]).unwrap();
            assert!(left.etag == right.etag);
            let tag = left.etag.clone();
            let read = |at| t.redeem(&a.object, ORIGIN, &cookie, at).map(|(g, _)| g);
            let end = now + LEASE;
            assert!(std::ptr::eq(read(end - tick).unwrap(), left));
            for at in [end, end + tick, end + gap - tick] {
                assert!(std::ptr::eq(read(at).unwrap(), right));
            }
            assert!(read(end + gap).is_none() && read(end + gap + tick).is_none());
            t.prune(end);
            assert!(t.redeem(&a.object, ORIGIN, &cookie, end).is_some());
            assert_eq!(available(&t.budget), (127, 96 * MIB - PNG.len()));
            t.prune(end + gap);
            assert_eq!(available(&t.budget), (128, 96 * MIB));
            let forget = now + VERSION_TTL;
            t.prune(forget - tick);
            assert_eq!(t.objects[&a.object].len(), 2);
            t.prune(forget);
            assert_eq!(t.objects[&a.object].len(), 1);
            t.prune(forget + gap);
            assert!(t.objects.is_empty() && t.entries.is_empty());
            tag
        };

        let fresh = issue(&next("a")).unwrap();
        assert!(fresh.object == a.object);
        let late = next("a");
        let renewed = issue(&next("a")).unwrap();
        store.deny_resource(&late.generation);
        let other = issue(&next("b")).unwrap();
        let (cookie, slow) = {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            let now = Instant::now();
            for old in [&a, &b, &fresh] {
                assert!(t.bind(&old.bind, ORIGIN, now).is_none());
            }
            let cookie = Sha256::digest(t.bind(&renewed.bind, ORIGIN, now).unwrap()).into();
            let (g, bytes) = t.redeem(&a.object, ORIGIN, &cookie, now).unwrap();
            assert!(g.etag == tag);
            (cookie, bytes.slice(1..))
        };
        assert!(store.deny(&next("a").generation));
        {
            let tunnels = store.tunnels.lock().unwrap();
            let t = &tunnels[&scope.0];
            assert!(grant(t, &other).etag == tag);
            assert!(
                t.redeem(&a.object, ORIGIN, &cookie, Instant::now())
                    .is_some()
            );
        }
        store.deny_resource(&next("b").generation);
        {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            assert!(t.bind(&other.bind, ORIGIN, Instant::now()).is_none());
            assert!(
                t.redeem(&a.object, ORIGIN, &cookie, Instant::now())
                    .is_none()
            );
            assert!(t.objects.is_empty() && t.codes.is_empty());
            assert_eq!(available(&t.budget), (127, 96 * MIB - PNG.len()));
        }
        assert_eq!(available(&store.budget), (511, 256 * MIB - PNG.len()));
        drop(slow);
        assert_eq!(available(&store.budget), (512, 256 * MIB));

        // A conflicting occupied address must not destroy the retry snapshot.
        let stable = issue(&next("a")).unwrap();
        assert!(stable.object == a.object);
        let mut retry = next("b");
        retry.retry = true;
        let random = issue(&retry).unwrap();
        assert!(random.object != a.object);
        {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            assert!(!grant(t, &random).stable);
            let key = &t.objects[&a.object][0];
            t.entries
                .get_mut(key)
                .unwrap()
                .version
                .as_mut()
                .unwrap()
                .etag
                .clear();
        }
        let before = available(&store.budget);
        assert!(matches!(issue(&next("b")), Err(ImageError::Invalid)));
        assert_eq!(available(&store.budget), before);
        assert!(store.current(&retry.generation));
        store.invalidate(&scope, Some("a"), None, None);
        assert!(issue(&next("b")).unwrap().object == a.object);
        let mut tunnels = store.tunnels.lock().unwrap();
        let t = tunnels.get_mut(&scope.0).unwrap();
        assert!(!t.objects.contains_key(&random.object));
        assert!(t.bind(&random.bind, ORIGIN, Instant::now()).is_none());
        assert_eq!(available(&t.budget), (127, 96 * MIB - PNG.len()));
    }

    fn synthetic_expiry_edges() {
        let tick = Duration::from_nanos(1);
        for delta in [Duration::ZERO, tick, tick * 2] {
            let edge = |until: Instant| until - tick + delta;
            let before = delta.is_zero();
            let store = ImageStore::new();
            let scope = store.open(ORIGIN.into(), false);
            let issue = || store.prepare(&request(&store, &scope, 0), png()).unwrap();
            let first = issue();
            let start = Instant::now();
            let second = issue();
            let end = Instant::now();
            let tag = {
                let mut tunnels = store.tunnels.lock().unwrap();
                let t = tunnels.get_mut(&scope.0).unwrap();
                let digest: [u8; 32] = Sha256::digest(&second.bind).into();
                let issued = t.codes[&digest].expires - BIND_TTL;
                assert!((start..=end).contains(&issued));
                let lease = issued + LEASE;
                let forget = issued + VERSION_TTL;
                let version = grant(t, &second);
                let tag = version.etag.clone();
                assert_eq!(version.lease.as_ref().unwrap().1, lease);
                assert_eq!(version.forget_at, forget);

                let value = t.bind(&first.bind, ORIGIN, end).unwrap();
                let cookie = Sha256::digest(&value).into();
                let at = edge(issued + BIND_TTL);
                let bound = t.bind(&second.bind, ORIGIN, at);
                assert_eq!(bound.is_some(), before);
                if before {
                    assert!(bound.unwrap() == value);
                    assert_eq!(t.cookie.as_ref().unwrap().expires, at + COOKIE_TTL);
                }
                assert!(t.bind(&second.bind, ORIGIN, at).is_none());
                let read = t.redeem(&second.object, ORIGIN, &cookie, edge(lease));
                assert_eq!(read.is_some(), before);
                assert!(grant(t, &second).lease.is_some());
                t.prune(edge(lease));
                assert_eq!(grant(t, &second).lease.is_some(), before);
                t.prune(edge(forget));
                assert_eq!(t.objects.contains_key(&second.object), before);
                assert_eq!(available(&t.budget), (128, 96 * MIB));
                assert_eq!(
                    store.keys.available_permits(),
                    if before { 4095 } else { 4096 }
                );
                tag
            };
            let fresh = issue();
            assert_eq!(fresh.object == second.object, before);
            {
                let mut tunnels = store.tunnels.lock().unwrap();
                let t = tunnels.get_mut(&scope.0).unwrap();
                assert_eq!(grant(t, &fresh).etag == tag, before);
                // The next prepare must also notice expiration without a cleanup pass.
                let members = &t.objects[&fresh.object];
                assert_eq!(members.len(), 1);
                let entry = t.entries.get_mut(&members[0]).unwrap();
                let expired = entry.version.as_mut().unwrap();
                expired.lease = None;
                expired.forget_at = Instant::now();
            }
            assert!(issue().object != fresh.object);
            synthetic_cookie_edge(delta);
        }
    }

    fn synthetic_cookie_edge(delta: Duration) {
        let store = ImageStore::new();
        let scope = store.open(ORIGIN.into(), false);
        let issue = || store.prepare(&request(&store, &scope, 0), png()).unwrap();
        let first = issue();
        let bound = Instant::now();
        let expires = bound + COOKIE_TTL;
        let cookie = {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            let cookie = t.bind(&first.bind, ORIGIN, bound).unwrap();
            assert_eq!(t.cookie.as_ref().unwrap().expires, expires);
            cookie
        };
        // Place a new successful RPC one second before cookie expiry on this timeline.
        let issued = expires - Duration::from_secs(1);
        store.prune(issued);
        let fresh = issue();
        let mut tunnels = store.tunnels.lock().unwrap();
        let t = tunnels.get_mut(&scope.0).unwrap();
        let code: [u8; 32] = Sha256::digest(&fresh.bind).into();
        t.codes.get_mut(&code).unwrap().expires = issued + BIND_TTL;
        let members = &t.objects[&fresh.object];
        assert_eq!(members.len(), 1);
        let entry = t.entries.get_mut(&members[0]).unwrap();
        let version = entry.version.as_mut().unwrap();
        version.lease.as_mut().unwrap().1 = issued + LEASE;
        version.forget_at = issued + VERSION_TTL;

        let old: [u8; 32] = Sha256::digest(cookie).into();
        let now = expires - Duration::from_nanos(1) + delta;
        let valid =
            |t: &Tunnel, digest: &[u8; 32]| t.redeem(&fresh.object, ORIGIN, digest, now).is_some();
        assert_eq!(valid(t, &old), now < expires);
        assert!(t.cookie.is_some());
        let rebound = t.bind(&fresh.bind, ORIGIN, now).unwrap();
        let new: [u8; 32] = Sha256::digest(rebound).into();
        assert_eq!(old == new, now < expires);
        assert_eq!(valid(t, &old), now < expires);
        assert!(valid(t, &new));
    }

    async fn http_expiry_edges() {
        use crate::tunnel::{HANDSHAKE_TIMEOUT, Heartbeat, MAX_ACTIVE, MAX_HANDSHAKES};
        use axum::body::Body;

        let store = Arc::new(ImageStore::new());
        let state = Arc::new(AppState {
            key: crate::key::Key::new("http expiry fixture".into(), [0; crate::channel::SALT_LEN]),
            observer_key: None,
            handshakes: Arc::new(Semaphore::new(MAX_HANDSHAKES)),
            active: Arc::new(Semaphore::new(MAX_ACTIVE)),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            hosts: crate::guard::HostPolicy::new("127.0.0.1", 8800, false),
            images: store.clone(),
            cwd: String::new(),
            upstream: crate::upstream::Upstream::explicit(String::new(), None, None),
            heartbeat: Heartbeat::DEFAULT,
            shutdown: CancellationToken::new(),
            tunnels: crate::routes::TunnelGroup::new(),
        });
        let scope = store.open(ORIGIN.into(), false);
        let issue = || store.prepare(&request(&store, &scope, 0), png()).unwrap();
        let first = issue();
        let link = issue();
        let (cookie, tag, code_end) = {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            let cookie = t.bind(&first.bind, ORIGIN, Instant::now()).unwrap();
            let code: [u8; 32] = Sha256::digest(&link.bind).into();
            (cookie, grant(t, &link).etag.clone(), t.codes[&code].expires)
        };
        let deadlines = || {
            let tunnels = store.tunnels.lock().unwrap();
            let t = &tunnels[&scope.0];
            let g = grant(t, &link);
            (
                g.lease.as_ref().unwrap().1,
                g.forget_at,
                t.cookie.as_ref().unwrap().expires,
            )
        };
        let original = deadlines();
        let get = |conditional: bool| {
            let mut req = axum::http::Request::builder()
                .uri(format!("{PREFIX}{}/{}", link.scope, link.object))
                .header(header::HOST, "127.0.0.1:8800")
                .header(header::COOKIE, format!("ref_img_{}={cookie}", link.scope));
            if conditional {
                req = req.header(header::IF_NONE_MATCH, tag.as_str());
            }
            serve(State(state.clone()), req.body(Body::empty()).unwrap())
        };
        assert_eq!(get(false).await.status(), StatusCode::OK);
        assert_eq!(get(true).await.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(deadlines(), original);
        if cfg!(debug_assertions) {
            return;
        }

        // Release only: real elapsed time, no cleanup task or clock adjustment.
        tokio::time::sleep_until(code_end.into()).await;
        {
            let mut tunnels = store.tunnels.lock().unwrap();
            let t = tunnels.get_mut(&scope.0).unwrap();
            assert!(Instant::now() >= code_end);
            assert_eq!(t.codes.len(), 1);
            assert!(t.bind(&link.bind, ORIGIN, Instant::now()).is_none());
        }
        assert_eq!(get(true).await.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(deadlines(), original);
        tokio::time::sleep_until(original.0.into()).await;
        assert!(Instant::now() >= original.0);
        for conditional in [false, true] {
            let response = get(conditional).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert!(!response.headers().contains_key(header::ETAG));
        }
        assert_eq!(deadlines(), original);
    }

    #[tokio::test]
    async fn all_reservations_and_expiry_edges() {
        key_capacity();
        code_capacity();
        object_capacity();
        byte_capacity();
        assert_eq!(BIND_TTL, Duration::from_secs(10));
        assert_eq!(LEASE, Duration::from_secs(30));
        assert_eq!(COOKIE_TTL, Duration::from_secs(120));
        assert_eq!(VERSION_TTL, Duration::from_secs(300));
        synthetic_expiry_edges();
        http_expiry_edges().await;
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
            assert!(matches!(
                store.prepare(stale, png()),
                Err(ImageError::Unbound)
            ));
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
