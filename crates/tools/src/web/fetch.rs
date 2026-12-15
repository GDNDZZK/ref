//! HTTP for `webfetch`: clients (environment proxies; direct for local hosts), browser-like
//! request headers, size-capped body reading and charset decoding.

use anyhow::{Result, anyhow, bail};
use encoding_rs::Encoding;
use ref_config::ProxyConfig;
use regex::Regex;
use reqwest::header::{
    ACCEPT, ACCEPT_LANGUAGE, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, USER_AGENT,
};
use reqwest::{Client, StatusCode, Url};
use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Largest response body read.
pub(super) const MAX_BODY: usize = 20 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Request timeout floor, so an expired deadline still fails through the request.
const MIN_REMAINING: Duration = Duration::from_millis(1);
/// Bytes of a page searched for a charset declaration.
const CHARSET_SNIFF_BYTES: usize = 4096;

const MAX_CUSTOM_CLIENTS: usize = 16;

pub struct Fetched {
    /// After redirects.
    pub url: Url,
    pub status: StatusCode,
    /// `Content-Type` header value ("" if missing).
    pub content_type: String,
    pub body: Vec<u8>,
}

impl Fetched {
    /// Media type without parameters, lower case.
    pub fn mime(&self) -> String {
        let ct = self.content_type.as_str();
        ct.split_once(';')
            .map_or(ct, |(media, _)| media)
            .trim()
            .to_ascii_lowercase()
    }
}

/// Engine and browser part shared by the user agents of all platforms.
const CHROME_TAIL: &str = "AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

/// A browser user agent: some sites serve bots an error page or a challenge.
fn browser_ua() -> String {
    let platform = if cfg!(windows) {
        "Windows NT 10.0; Win64; x64"
    } else if cfg!(target_os = "macos") {
        "Macintosh; Intel Mac OS X 10_15_7"
    } else {
        "X11; Linux x86_64"
    };
    format!("Mozilla/5.0 ({platform}) {CHROME_TAIL}")
}

/// Honest user agent, used after a Cloudflare bot challenge (they often let declared bots through).
fn honest_ua() -> String {
    format!(
        "ref/{} (coding agent; +https://github.com/GDNDZZK/ref)",
        ref_proto::APP_VERSION
    )
}

/// `Accept-Language` from the locale (`LC_ALL` / `LC_MESSAGES` / `LANG`), English as fallback.
pub fn accept_language() -> String {
    let loc = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    accept_language_for(&loc)
}

/// `zh_CN.UTF-8` → `zh-CN,zh;q=0.9,en;q=0.8`.
pub fn accept_language_for(loc: &str) -> String {
    let tag = loc
        .split_once(['.', '@'])
        .map_or(loc, |(tag, _)| tag)
        .replace('_', "-");
    let lang = tag
        .split_once('-')
        .map_or(tag.as_str(), |(lang, _)| lang)
        .to_ascii_lowercase();
    let neutral_locale = matches!(lang.as_str(), "c" | "posix" | "en");
    if lang.len() < 2 || neutral_locale {
        return "en-US,en;q=0.9".into();
    }
    if tag.contains('-') {
        format!("{tag},{lang};q=0.9,en;q=0.8")
    } else {
        format!("{lang},en;q=0.8")
    }
}

fn base_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
}

fn build(direct: bool) -> Result<Client, String> {
    let mut b = base_builder();
    if direct {
        b = b.no_proxy();
    }
    b.build()
        .map_err(|e| format!("cannot create HTTP client: {e}"))
}

fn client(direct: bool) -> Result<&'static Client> {
    static ENV: OnceLock<Result<Client, String>> = OnceLock::new();
    static DIRECT: OnceLock<Result<Client, String>> = OnceLock::new();
    let c = if direct {
        DIRECT.get_or_init(|| build(true))
    } else {
        ENV.get_or_init(|| {
            build(false).or_else(|e| {
                tracing::warn!("webfetch: {e}; proxies from the environment are not used");
                build(true)
            })
        })
    };
    c.as_ref().map_err(|e| anyhow!("{e}"))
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

fn custom_client(raw: &str) -> Result<Client> {
    static CUSTOM_CLIENTS: LazyLock<Mutex<VecDeque<(String, Client)>>> =
        LazyLock::new(|| Mutex::new(VecDeque::new()));

    let url = validate_proxy_url(raw)?;
    let key = url.as_str().to_string();

    {
        let mut cache = CUSTOM_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
            let entry = cache
                .remove(pos)
                .expect("position from iter().position() is in bounds");
            let c = entry.1.clone();
            cache.push_back(entry);
            return Ok(c);
        }
    }

    let redacted = redact_proxy_url(&url);
    let req_proxy = reqwest::Proxy::all(url)
        .map_err(|e| anyhow!("invalid proxy {redacted}: {}", e.without_url()))?;
    let c = base_builder()
        .no_proxy()
        .proxy(req_proxy)
        .build()
        .map_err(|e| {
            anyhow!(
                "failed to build HTTP client for proxy {redacted}: {}",
                e.without_url()
            )
        })?;

    let mut cache = CUSTOM_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
        let entry = cache
            .remove(pos)
            .expect("position from iter().position() is in bounds");
        let existing = entry.1.clone();
        cache.push_back(entry);
        return Ok(existing);
    }
    if cache.len() >= MAX_CUSTOM_CLIENTS {
        cache.pop_front();
    }
    cache.push_back((key, c.clone()));
    Ok(c)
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
                "webfetch: ignoring invalid system HTTP proxy: {}",
                e.without_url()
            ),
        }
    }
    if let Some(url) = &sys_proxy.https {
        match reqwest::Proxy::https(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!(
                "webfetch: ignoring invalid system HTTPS proxy: {}",
                e.without_url()
            ),
        }
    }
    if let Some(url) = &sys_proxy.all {
        match reqwest::Proxy::all(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!(
                "webfetch: ignoring invalid system ALL proxy: {}",
                e.without_url()
            ),
        }
    }
    builder
}

fn system_desktop_client(desktop: ref_sys::proxy::SystemProxy) -> Result<Client> {
    static DESKTOP_CLIENT: Mutex<Option<(ref_sys::proxy::SystemProxy, Client)>> = Mutex::new(None);
    {
        let cache = DESKTOP_CLIENT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_proxy, c)) = &*cache
            && cached_proxy == &desktop
        {
            return Ok(c.clone());
        }
    }
    let c = apply_system_proxy(base_builder(), &desktop)
        .build()
        .map_err(|e| anyhow!("cannot create HTTP client: {e}"))?;
    let mut cache = DESKTOP_CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    *cache = Some((desktop, c.clone()));
    Ok(c)
}

fn client_for(url: &Url, proxy: &ProxyConfig) -> Result<Client> {
    match proxy {
        ProxyConfig::System => {
            if url.host_str().is_some_and(bypass_proxy) {
                return Ok(client(true)?.clone());
            }
            if let Some(desktop) = ref_sys::proxy::linux_desktop_proxy() {
                return system_desktop_client(desktop);
            }
            Ok(client(false)?.clone())
        }
        ProxyConfig::Direct => Ok(client(true)?.clone()),
        ProxyConfig::Custom(raw) => custom_client(raw),
        ProxyConfig::Invalid(reason) => bail!("invalid proxy configuration: {reason}"),
    }
}

/// Local and private hosts are fetched without a proxy, as are hosts matching a wildcard
/// `NO_PROXY` entry (`127.*`, `*.corp`): reqwest only understands suffixes and CIDRs.
pub fn bypass_proxy(host: &str) -> bool {
    let h = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        let local = match ip {
            IpAddr::V4(v) => {
                v.is_loopback() || v.is_private() || v.is_link_local() || v.is_unspecified()
            }
            IpAddr::V6(v) => {
                v.is_loopback()
                    || v.is_unique_local()
                    || v.is_unicast_link_local()
                    || v.is_unspecified()
                    || v.to_ipv4_mapped()
                        .is_some_and(|m| m.is_loopback() || m.is_private())
            }
        };
        if local {
            return true;
        }
    }
    let list = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    list.split(',')
        .map(str::trim)
        .filter(|e| e.contains('*'))
        .any(|e| glob(&e.to_ascii_lowercase(), &h))
}

/// `*` matches any run of characters.
fn glob(pat: &str, s: &str) -> bool {
    let parts: Vec<&str> = pat.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !s.starts_with(first) || s.len() < first.len() + last.len() || !s.ends_with(last) {
        return false;
    }
    let mut rest = &s[first.len()..s.len() - last.len()];
    for p in &parts[1..parts.len() - 1] {
        match rest.find(p) {
            Some(i) => rest = &rest[i + p.len()..],
            None => return false,
        }
    }
    true
}

/// GET `url`. Follows redirects; gives up at `deadline` or on cancel. A Cloudflare bot
/// challenge (403 + `cf-mitigated: challenge`) is retried once with an honest user agent.
pub async fn get(
    url: &Url,
    accept: &str,
    extra: &HeaderMap,
    deadline: Instant,
    cancel: &CancellationToken,
    proxy: &ProxyConfig,
) -> Result<Fetched> {
    let c = client_for(url, proxy)?;
    let send = |ua: String| {
        let left = deadline
            .saturating_duration_since(Instant::now())
            .max(MIN_REMAINING);
        c.get(url.clone())
            .header(USER_AGENT, ua)
            .header(ACCEPT, accept)
            .header(ACCEPT_LANGUAGE, accept_language())
            .headers(extra.clone())
            .timeout(left)
            .send()
    };
    let mut resp = cancellable(send(browser_ua()), cancel)
        .await?
        .map_err(|e| request_error(e, url))?;
    if resp.status() == StatusCode::FORBIDDEN
        && resp
            .headers()
            .get("cf-mitigated")
            .is_some_and(|v| v == "challenge")
    {
        resp = cancellable(send(honest_ua()), cancel)
            .await?
            .map_err(|e| request_error(e, url))?;
    }
    let status = resp.status();
    let final_url = resp.url().clone();
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let declared = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if let Some(n) = declared
        && n > MAX_BODY as u64
    {
        bail!(
            "Response too large: {} (limit {}). Download it with bash (curl -o) instead.",
            crate::util::human_bytes(n),
            crate::util::human_bytes(MAX_BODY as u64)
        );
    }
    let mut body = Vec::with_capacity(declared.unwrap_or(0).min(MAX_BODY as u64) as usize);
    while let Some(chunk) = cancellable(resp.chunk(), cancel)
        .await?
        .map_err(|e| request_error(e, url))?
    {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BODY {
            bail!(
                "Response too large: over {}. Download it with bash (curl -o) instead.",
                crate::util::human_bytes(MAX_BODY as u64)
            );
        }
    }
    Ok(Fetched {
        url: final_url,
        status,
        content_type,
        body,
    })
}

async fn cancellable<T>(f: impl Future<Output = T>, cancel: &CancellationToken) -> Result<T> {
    tokio::select! {
        r = f => Ok(r),
        _ = cancel.cancelled() => Err(anyhow!("Request cancelled")),
    }
}

fn request_error(e: reqwest::Error, url: &Url) -> anyhow::Error {
    if e.is_timeout() {
        return anyhow!("Request timed out: {url}");
    }
    // The innermost cause says what went wrong (DNS, refused, TLS, …).
    let mut msg = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        let t = s.to_string();
        if !msg.contains(&t) {
            msg.push_str(": ");
            msg.push_str(&t);
        }
        src = s.source();
    }
    anyhow!("{msg}")
}

/// Decodes text: BOM, then the `Content-Type` charset, then (HTML / XML) a `<meta charset>` or
/// XML declaration, then UTF-8 if valid, else a guess from the bytes (and the host's TLD).
pub fn decode(bytes: &[u8], content_type: &str, markup: bool, host: Option<&str>) -> String {
    if let Some((enc, n)) = Encoding::for_bom(bytes) {
        return enc.decode_without_bom_handling(&bytes[n..]).0.into_owned();
    }
    let declared =
        charset_param(content_type).or_else(|| markup.then(|| meta_charset(bytes)).flatten());
    if let Some(enc) = declared.and_then(|l| Encoding::for_label(l.trim().as_bytes())) {
        // A page cannot really be UTF-16 if its declaration was readable as ASCII.
        let enc = if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
            encoding_rs::UTF_8
        } else {
            enc
        };
        return enc.decode_without_bom_handling(bytes).0.into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    let mut det = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    det.feed(bytes, true);
    let tld = host.and_then(|h| h.rsplit('.').next()).map(str::as_bytes);
    det.guess(tld, chardetng::Utf8Detection::Allow)
        .decode_without_bom_handling(bytes)
        .0
        .into_owned()
}

fn charset_param(content_type: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| v.trim().trim_matches(['"', '\'']).to_string())
    })
}

fn meta_charset(bytes: &[u8]) -> Option<String> {
    static META: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<meta[^>]*?charset\s*=\s*["']?\s*([A-Za-z0-9_:.\-]+)"#).unwrap()
    });
    static XML: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<\?xml[^>]*encoding\s*=\s*["']([A-Za-z0-9_:.\-]+)"#).unwrap()
    });
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(CHARSET_SNIFF_BYTES)]);
    XML.captures(&head)
        .or_else(|| META.captures(&head))
        .map(|c| c[1].to_string())
}
