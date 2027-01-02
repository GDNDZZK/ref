//! Shared outbound HTTP client builder honoring global `ProxyConfig`.

use anyhow::{Result, anyhow, bail};
use hyper_util::client::proxy::matcher::Matcher;
use ref_config::ProxyConfig;
use reqwest::Url;
use std::time::Duration;

const API_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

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

fn proxy_matcher_accepts(proxy_url: &Url) -> bool {
    let Ok(probe) = "https://example.invalid/".parse() else {
        return false;
    };
    Matcher::builder()
        .all(proxy_url.as_str())
        .build()
        .intercept(&probe)
        .is_some()
}

pub(crate) fn validate_proxy_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|e| anyhow!("invalid proxy URL: {e}"))?;
    if !matches!(
        url.scheme(),
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
    ) {
        bail!("unsupported proxy scheme {:?}", url.scheme());
    }
    let Some(host) = url.host_str().filter(|h| !h.is_empty()) else {
        bail!("proxy URL must include a non-empty host");
    };
    if url.fragment().is_some() {
        bail!("proxy URL must not contain a fragment");
    }
    if host.contains('%') || !proxy_matcher_accepts(&url) {
        bail!("proxy URL has an unsupported host or authority");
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

pub(crate) fn resolve_desktop_proxy(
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
                "http: ignoring invalid system HTTP proxy: {}",
                e.without_url()
            ),
        }
    }
    if let Some(url) = &sys_proxy.https {
        match reqwest::Proxy::https(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!(
                "http: ignoring invalid system HTTPS proxy: {}",
                e.without_url()
            ),
        }
    }
    if let Some(url) = &sys_proxy.all {
        match reqwest::Proxy::all(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!(
                "http: ignoring invalid system ALL proxy: {}",
                e.without_url()
            ),
        }
    }
    builder
}

/// Applies `ProxyConfig` and an optional Linux desktop proxy snapshot to a client builder.
fn apply_proxy(
    mut builder: reqwest::ClientBuilder,
    target_url: &Url,
    proxy: &ProxyConfig,
    desktop_proxy: Option<&ref_sys::proxy::SystemProxy>,
) -> Result<reqwest::ClientBuilder> {
    if is_loopback(target_url) {
        return Ok(builder.no_proxy());
    }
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
    Ok(builder)
}

fn http_builder(
    target_url: &Url,
    proxy: &ProxyConfig,
    request_timeout: Option<Duration>,
    desktop_proxy: Option<&ref_sys::proxy::SystemProxy>,
) -> Result<reqwest::ClientBuilder> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(API_CONNECT_TIMEOUT)
        .user_agent(format!("ref/{}", ref_proto::APP_VERSION));
    if let Some(t) = request_timeout {
        builder = builder.timeout(t);
    }
    apply_proxy(builder, target_url, proxy, desktop_proxy)
}

/// Builds a `reqwest::Client` using an already-resolved desktop proxy snapshot.
pub(crate) fn build_http_client_with_desktop_proxy(
    target_url: &Url,
    proxy: &ProxyConfig,
    request_timeout: Option<Duration>,
    desktop_proxy: Option<&ref_sys::proxy::SystemProxy>,
) -> Result<reqwest::Client> {
    http_builder(target_url, proxy, request_timeout, desktop_proxy)?
        .build()
        .map_err(|e| anyhow!("building HTTP client: {}", e.without_url()))
}

/// Subscription URLs and validators can contain secrets. Never forward them to
/// another origin (including a downgrade), or use the source URL as Referer.
pub(crate) fn subscription_client(url: &Url, proxy: &ProxyConfig) -> Result<reqwest::Client> {
    let desktop = resolve_desktop_proxy(url, proxy);
    let origin = url.origin();
    let has_credentials = !url.username().is_empty() || url.password().is_some();
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        let next = attempt.url();
        if attempt.previous().len() >= 10
            || has_credentials
            || next.origin() != origin
            || !next.username().is_empty()
            || next.password().is_some()
        {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    Ok(
        http_builder(url, proxy, Some(API_REQUEST_TIMEOUT), desktop.as_ref())?
            .referer(false)
            .redirect(policy)
            .build()?,
    )
}

/// Builds a `reqwest::Client` honoring top-level `ProxyConfig` (failing closed on `Invalid`).
pub(crate) fn build_http_client(
    target_url: &Url,
    proxy: &ProxyConfig,
    request_timeout: Option<Duration>,
) -> Result<reqwest::Client> {
    let desktop_proxy = resolve_desktop_proxy(target_url, proxy);
    build_http_client_with_desktop_proxy(target_url, proxy, request_timeout, desktop_proxy.as_ref())
}
