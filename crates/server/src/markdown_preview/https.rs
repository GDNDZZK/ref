#[cfg(test)]
mod tests;

use super::{Config, MAX_BYTES, Preview, Result, authorize, blocking, limited_read};
use super::{Limit, Permission, Redirect, Timeout, Unavailable};
use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use ref_config::ProxyConfig;
use ref_sys::proxy::SystemProxy;
use reqwest::header::{CONTENT_ENCODING, CONTENT_RANGE, HeaderValue, LOCATION};
use reqwest::{Client, ClientBuilder, Request, Response, StatusCode, Url};
use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 10;

pub(super) fn parse(raw: &str) -> Result<Url> {
    let (scheme, rest) = raw.split_once("://").ok_or(Permission)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap();
    if !scheme.eq_ignore_ascii_case("https") || authority.is_empty() || authority.contains('@') {
        return Err(Permission);
    }
    if raw.contains('\\') || raw.chars().any(char::is_control) || raw.trim() != raw {
        return Err(Permission);
    }
    let mut url = Url::parse(raw).map_err(|_| Permission)?;
    if !url.username().is_empty() || url.password().is_some() || url.port() == Some(0) {
        return Err(Permission);
    }
    if url.host_str().is_none_or(|host| host.ends_with('.')) {
        return Err(Permission);
    }
    url.set_fragment(None);
    Ok(url)
}

fn validate_host(host: &str) -> Result<()> {
    let name = host.trim_end_matches('.');
    let special = [
        "localhost",
        "local",
        "localdomain",
        "internal",
        "home",
        "lan",
        "arpa",
        "onion",
        "test",
        "invalid",
        "example",
        "alt",
    ];
    if !name.contains('.') || special.contains(&name.rsplit('.').next().unwrap()) {
        return Err(Permission);
    }
    for label in name.split('.') {
        let valid = label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !valid || label.is_empty() || label.starts_with('-') || label.ends_with('-') {
            return Err(Permission);
        }
    }
    Ok(())
}

/// Global unicast only. Exclude special-purpose allocations, transition mechanisms
/// and the Azure platform address even when a name also has a public answer.
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => !matches!(
            v4.octets(),
            [0 | 10 | 127 | 224.., ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [168, 63, 129, 16]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 31, 196, _]
                | [192, 52, 193, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [192, 175, 48, _]
                | [198, 18..=19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(v6) => {
            let [first, second, ..] = v6.segments();
            (0x2000..=0x3fff).contains(&first)
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
                && !v6.segments().starts_with(&[0x2620, 0x4f, 0x8000])
        }
    }
}

fn validate_host_or_public_ip(url: &Url) -> Result<()> {
    let host = url.host_str().ok_or(Permission)?;
    if url.port_or_known_default().is_none() {
        return Err(Permission);
    }
    match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) if public(ip) => Ok(()),
        Ok(_) => Err(Permission),
        Err(_) => validate_host(host),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ProxySpec {
    url: Url,
    http_auth: Option<HeaderValue>,
}

impl fmt::Debug for ProxySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut redacted = self.url.clone();
        if !redacted.username().is_empty() {
            let _ = redacted.set_username("***");
        }
        if redacted.password().is_some() {
            let _ = redacted.set_password(Some("***"));
        }
        f.debug_struct("ProxySpec")
            .field("url", &redacted.as_str())
            .field("has_http_auth", &self.http_auth.is_some())
            .finish()
    }
}

impl ProxySpec {
    fn from_intercept(intercept: Intercept, target_url: &Url) -> Result<Self> {
        let proxy_uri = intercept.uri();
        let scheme = proxy_uri.scheme_str().ok_or(Permission)?;
        let authority = proxy_uri.authority().ok_or(Permission)?;
        let raw_proxy = if let Some((user, pass)) = intercept.raw_auth() {
            let user = utf8_percent_encode(user, NON_ALPHANUMERIC);
            let pass = utf8_percent_encode(pass, NON_ALPHANUMERIC);
            format!("{scheme}://{user}:{pass}@{authority}/")
        } else {
            format!("{scheme}://{authority}/")
        };
        let mut url = crate::http::validate_proxy_url(&raw_proxy).map_err(|_| Permission)?;
        if url.port().is_none()
            && matches!(url.scheme(), "socks4" | "socks4a" | "socks5" | "socks5h")
        {
            url.set_port(Some(1080)).map_err(|_| Permission)?;
        }
        let spec = Self {
            url,
            http_auth: intercept.basic_auth().cloned(),
        };
        if !spec.intercepts(target_url) {
            return Err(Permission);
        }
        Ok(spec)
    }

    fn intercepts(&self, target_url: &Url) -> bool {
        let Ok(target_uri) = target_url.as_str().parse() else {
            return false;
        };
        Matcher::builder()
            .all(self.url.as_str())
            .build()
            .intercept(&target_uri)
            .is_some()
    }

    /// `socks4://` and `socks5://` resolve the target hostname locally in `reqwest`
    /// before forwarding the resolved IP to the proxy; `http://`, `https://`,
    /// `socks4a://`, and `socks5h://` delegate DNS resolution to the remote proxy.
    fn uses_local_dns(&self) -> bool {
        matches!(self.url.scheme(), "socks4" | "socks5")
    }

    fn to_reqwest_proxy(&self) -> Result<reqwest::Proxy> {
        let mut proxy = reqwest::Proxy::all(self.url.clone()).map_err(|_| Permission)?;
        if let Some(auth) = &self.http_auth {
            proxy = proxy.custom_http_auth(auth.clone());
        }
        Ok(proxy)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Route {
    Direct,
    Proxy(ProxySpec),
}

fn desktop_proxy_intercept(url: &Url, desktop: &SystemProxy) -> Option<Intercept> {
    let uri = url.as_str().parse().ok()?;
    let mut builder = Matcher::builder();
    if let Some(http) = desktop.http.as_deref() {
        builder = builder.http(http);
    }
    if let Some(https) = desktop.https.as_deref() {
        builder = builder.https(https);
    }
    if let Some(all) = desktop.all.as_deref() {
        builder = builder.all(all);
    }
    if let Some(no) = desktop.no_proxy_csv() {
        builder = builder.no(no);
    }
    builder.build().intercept(&uri)
}

fn resolve_route(url: &Url, proxy: &ProxyConfig) -> Result<Route> {
    match proxy {
        ProxyConfig::Direct => Ok(Route::Direct),
        ProxyConfig::Invalid(_) => Err(Permission),
        ProxyConfig::Custom(raw) => {
            let proxy_url = crate::http::validate_proxy_url(raw).map_err(|_| Permission)?;
            let target_uri = url.as_str().parse().map_err(|_| Permission)?;
            let intercept = Matcher::builder()
                .all(proxy_url.as_str())
                .build()
                .intercept(&target_uri)
                .ok_or(Permission)?;
            Ok(Route::Proxy(ProxySpec::from_intercept(intercept, url)?))
        }
        ProxyConfig::System => {
            let target_uri = url.as_str().parse().map_err(|_| Permission)?;
            if let Some(intercept) = Matcher::from_system().intercept(&target_uri) {
                return Ok(Route::Proxy(ProxySpec::from_intercept(intercept, url)?));
            }
            if let Some(desktop) = crate::http::resolve_desktop_proxy(url, proxy)
                && let Some(intercept) = desktop_proxy_intercept(url, &desktop)
            {
                return Ok(Route::Proxy(ProxySpec::from_intercept(intercept, url)?));
            }
            Ok(Route::Direct)
        }
    }
}

trait Transport {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>>;
    async fn send(&self, request: Request, pinned: &[SocketAddr]) -> Result<Response>;
    async fn send_proxied(
        &self,
        request: Request,
        proxy: &ProxySpec,
        pinned: Option<&[SocketAddr]>,
    ) -> Result<Response>;
}

struct NoDns;

impl reqwest::dns::Resolve for NoDns {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err("unpinned host".into()) })
    }
}

struct Live;

fn network_error(err: reqwest::Error) -> super::PreviewError {
    if err.is_timeout() {
        Timeout
    } else {
        Unavailable
    }
}

fn base_client_builder() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .referer(false)
        .connect_timeout(CONNECT_TIMEOUT)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
}

fn proxied_client(url: &Url, proxy: &ProxySpec, pinned: Option<&[SocketAddr]>) -> Result<Client> {
    if !proxy.intercepts(url) {
        return Err(Permission);
    }
    let mut builder = base_client_builder()
        .no_proxy()
        .proxy(proxy.to_reqwest_proxy()?);
    if proxy.uses_local_dns() {
        let addrs = pinned.filter(|a| !a.is_empty()).ok_or(Permission)?;
        let name = url.host_str().ok_or(Permission)?;
        builder = builder.resolve_to_addrs(name, addrs);
    }
    builder.build().map_err(network_error)
}

impl Transport for Live {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
        let name = host.to_owned();
        blocking(move || {
            (name.as_str(), port)
                .to_socket_addrs()
                .map(Iterator::collect)
                .map_err(|_| Unavailable)
        })
        .await
    }

    async fn send(&self, request: Request, pinned: &[SocketAddr]) -> Result<Response> {
        let name = request.url().host_str().ok_or(Permission)?;
        let client = base_client_builder()
            .no_proxy()
            .dns_resolver(NoDns)
            .resolve_to_addrs(name, pinned)
            .build()
            .map_err(network_error)?;
        let response = client.execute(request).await.map_err(network_error)?;
        if !response
            .remote_addr()
            .is_some_and(|addr| pinned.contains(&addr))
        {
            return Err(Permission);
        }
        Ok(response)
    }

    async fn send_proxied(
        &self,
        request: Request,
        proxy: &ProxySpec,
        pinned: Option<&[SocketAddr]>,
    ) -> Result<Response> {
        let client = proxied_client(request.url(), proxy, pinned)?;
        client.execute(request).await.map_err(network_error)
    }
}

async fn addresses(url: &Url, transport: &impl Transport) -> Result<Vec<SocketAddr>> {
    validate_host_or_public_ip(url)?;
    let host = url.host_str().ok_or(Permission)?;
    let port = url.port_or_known_default().ok_or(Permission)?;
    let addrs = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => transport.resolve(host, port).await?,
    };
    if addrs.is_empty() {
        return Err(Unavailable);
    }
    if !addrs.iter().all(|addr| public(addr.ip())) {
        return Err(Permission);
    }
    Ok(addrs)
}

fn redirected(base: &Url, response: &Response) -> Result<(Url, String)> {
    let locations = response.headers().get_all(LOCATION);
    let mut values = locations.iter();
    let location = values
        .next()
        .ok_or(Redirect)?
        .to_str()
        .map_err(|_| Redirect)?;
    if values.next().is_some() || location.is_empty() || location.contains('\\') {
        return Err(Redirect);
    }
    let absolute = if location.starts_with("//") {
        format!("https:{location}")
    } else if location
        .split(['/', '?', '#'])
        .next()
        .unwrap()
        .contains(':')
    {
        location.to_owned()
    } else {
        base.join(location).map_err(|_| Redirect)?.to_string()
    };
    let next = parse(&absolute).map_err(|_| Redirect)?;
    Ok((next, absolute))
}

async fn read_response(mut response: Response) -> Result<Vec<u8>> {
    if response.status() != StatusCode::OK || response.headers().contains_key(CONTENT_RANGE) {
        return Err(Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BYTES as u64)
    {
        return Err(Limit);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if chunk.len() > MAX_BYTES - bytes.len() {
            return Err(Limit);
        }
        bytes.extend_from_slice(&chunk);
    }
    let mut encodings = response.headers().get_all(CONTENT_ENCODING).iter();
    let Some(encoding) = encodings.next() else {
        return Ok(bytes);
    };
    if encodings.next().is_some() {
        return Err(Unavailable);
    }
    let encoding = encoding
        .to_str()
        .map_err(|_| Unavailable)?
        .to_ascii_lowercase();
    blocking(move || match encoding.as_str() {
        "identity" => Ok(bytes),
        "gzip" => limited_read(flate2::read::MultiGzDecoder::new(bytes.as_slice())),
        "deflate" => limited_read(flate2::read::ZlibDecoder::new(bytes.as_slice())),
        "br" => limited_read(brotli::Decompressor::new(bytes.as_slice(), 4096)),
        _ => Err(Unavailable),
    })
    .await
}

async fn follow<F: Future<Output = Result<()>>>(
    mut url: Url,
    mut raw: String,
    cfg: &Config,
    agent: &str,
    transport: &impl Transport,
    recheck: impl Fn() -> F,
) -> Result<Vec<u8>> {
    let mut seen = HashSet::new();
    for hop in 0..=MAX_REDIRECTS {
        if !seen.insert(url.clone()) {
            return Err(Redirect);
        }
        recheck().await?;
        authorize(cfg, agent, "webfetch", &raw)?;
        authorize(cfg, agent, "webfetch", url.as_str())?;
        validate_host_or_public_ip(&url)?;
        let (target, proxy) = (url.clone(), cfg.proxy.clone());
        let route = blocking(move || resolve_route(&target, &proxy)).await?;
        recheck().await?;
        let response = match route {
            Route::Direct => {
                let pinned = addresses(&url, transport).await?;
                recheck().await?;
                let request = Request::new(reqwest::Method::GET, url.clone());
                transport.send(request, &pinned).await?
            }
            Route::Proxy(proxy) => {
                // Local-DNS SOCKS (`socks4`/`socks5`) resolves target names on this host
                // before handing the IP to the proxy, so validate and pin public IPs here.
                // `http`, `https`, `socks4a`, and `socks5h` resolve DNS on the remote proxy.
                let pinned = if proxy.uses_local_dns() {
                    let addrs = addresses(&url, transport).await?;
                    recheck().await?;
                    Some(addrs)
                } else {
                    None
                };
                let request = Request::new(reqwest::Method::GET, url.clone());
                transport
                    .send_proxied(request, &proxy, pinned.as_deref())
                    .await?
            }
        };
        match response.status() {
            StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
                if hop < MAX_REDIRECTS =>
            {
                (url, raw) = redirected(&url, &response)?;
            }
            status if status.is_redirection() => return Err(Redirect),
            _ => return read_response(response).await,
        }
    }
    Err(Redirect)
}

pub(super) async fn fetch_https(url: Url, raw: String, preview: &Arc<Preview>) -> Result<Vec<u8>> {
    let b = &preview.binding;
    let work = follow(url, raw, &b.cfg, &b.agent, &Live, || {
        let p = preview.clone();
        blocking(move || p.recheck())
    });
    with_deadline(TOTAL_TIMEOUT, work).await
}

async fn with_deadline(
    deadline: Duration,
    work: impl Future<Output = Result<Vec<u8>>>,
) -> Result<Vec<u8>> {
    tokio::time::timeout(deadline, work)
        .await
        .map_err(|_| Timeout)?
}
