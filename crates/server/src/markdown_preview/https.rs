#[cfg(test)]
mod tests;

use super::{Config, MAX_BYTES, Preview, Result, authorize, blocking, limited_read};
use super::{Limit, Permission, Redirect, Timeout, Unavailable};
use ref_config::ProxyConfig;
use reqwest::header::{CONTENT_ENCODING, CONTENT_RANGE, LOCATION};
use reqwest::{Client, Request, Response, StatusCode, Url};
use std::collections::HashSet;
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

fn direct(url: &Url, proxy: &ProxyConfig) -> Result<()> {
    match proxy {
        ProxyConfig::Direct => Ok(()),
        ProxyConfig::Custom(_) | ProxyConfig::Invalid(_) => Err(Permission),
        ProxyConfig::System => {
            let uri = url.as_str().parse().map_err(|_| Permission)?;
            let matcher = hyper_util::client::proxy::matcher::Matcher::from_system();
            if matcher.intercept(&uri).is_some()
                || crate::http::resolve_desktop_proxy(url, proxy).is_some()
            {
                return Err(Permission);
            }
            Ok(())
        }
    }
}

trait Transport {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>>;
    async fn send(&self, request: Request, pinned: &[SocketAddr]) -> Result<Response>;
}

struct Direct;

impl reqwest::dns::Resolve for Direct {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err("unpinned host".into()) })
    }
}

fn network_error(err: reqwest::Error) -> super::PreviewError {
    if err.is_timeout() {
        Timeout
    } else {
        Unavailable
    }
}

impl Transport for Direct {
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
        let client = Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .connect_timeout(CONNECT_TIMEOUT)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .dns_resolver(Direct)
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
}

async fn addresses(url: &Url, transport: &impl Transport) -> Result<Vec<SocketAddr>> {
    let host = url.host_str().ok_or(Permission)?;
    let port = url.port_or_known_default().ok_or(Permission)?;
    let addrs = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => {
            validate_host(host)?;
            transport.resolve(host, port).await?
        }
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
        let (target, proxy) = (url.clone(), cfg.proxy.clone());
        blocking(move || direct(&target, &proxy)).await?;
        recheck().await?;
        let pinned = addresses(&url, transport).await?;
        recheck().await?;
        let request = Request::new(reqwest::Method::GET, url.clone());
        let response = transport.send(request, &pinned).await?;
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
    let work = follow(url, raw, &b.cfg, &b.agent, &Direct, || {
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
