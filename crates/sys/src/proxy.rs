//! Linux desktop system proxy discovery (GNOME `gsettings` and KDE `kioslaverc`).
//!
//! `reqwest 0.13` / `hyper-util` only read proxy environment variables on Linux and ignore
//! desktop session settings. This module parses GNOME and KDE proxy configurations so HTTP
//! clients can apply them when `ProxyConfig::System` / `ProxySetting::System` is selected
//! and no `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` environment variable is set.

use std::borrow::Cow;
use std::fmt;
use std::fmt::Write as _;
use std::net::Ipv6Addr;

/// System proxy settings discovered from the desktop environment.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SystemProxy {
    pub http: Option<String>,
    pub https: Option<String>,
    pub all: Option<String>,
    pub no_proxy: Vec<String>,
}

fn redact_proxy_credential(raw: &str) -> Cow<'_, str> {
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Cow::Borrowed(raw);
    };
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(auth_end);
    let Some((_, host)) = authority.rsplit_once('@') else {
        return Cow::Borrowed(raw);
    };
    Cow::Owned(format!("{scheme}://***@{host}{suffix}"))
}

impl fmt::Debug for SystemProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let http = self.http.as_deref().map(redact_proxy_credential);
        let https = self.https.as_deref().map(redact_proxy_credential);
        let all = self.all.as_deref().map(redact_proxy_credential);
        f.debug_struct("SystemProxy")
            .field("http", &http)
            .field("https", &https)
            .field("all", &all)
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}

impl SystemProxy {
    /// Returns `true` when no HTTP, HTTPS, or catch-all proxy URL is configured.
    pub fn is_empty(&self) -> bool {
        self.http.is_none() && self.https.is_none() && self.all.is_none()
    }

    /// Formats `no_proxy` entries into a comma-separated string suitable for
    /// `reqwest::NoProxy::from_string`, normalizing IPv4/domain wildcards.
    /// Returns `None` if no valid entries remain.
    pub fn no_proxy_csv(&self) -> Option<String> {
        let normalized: Vec<String> = self
            .no_proxy
            .iter()
            .filter_map(|entry| normalize_no_proxy_entry(entry))
            .collect();
        if normalized.is_empty() {
            None
        } else {
            Some(normalized.join(","))
        }
    }
}

fn normalize_no_proxy_entry(raw: &str) -> Option<String> {
    let entry = raw.trim();
    if entry.is_empty() || entry.eq_ignore_ascii_case("<local>") {
        return None;
    }
    if entry == "*" {
        return Some("*".to_string());
    }
    if let Some(prefix) = entry.strip_suffix(".*") {
        let parse_octet = |s: &str| -> Option<u8> {
            (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u8>().ok())
                .flatten()
        };
        let parts: Vec<&str> = prefix.split('.').collect();
        match parts.as_slice() {
            [a] => {
                if let Some(a) = parse_octet(a) {
                    return Some(format!("{a}.0.0.0/8"));
                }
            }
            [a, b] => {
                if let (Some(a), Some(b)) = (parse_octet(a), parse_octet(b)) {
                    return Some(format!("{a}.{b}.0.0/16"));
                }
            }
            [a, b, c] => {
                if let (Some(a), Some(b), Some(c)) =
                    (parse_octet(a), parse_octet(b), parse_octet(c))
                {
                    return Some(format!("{a}.{b}.{c}.0/24"));
                }
            }
            _ => {}
        }
    }
    if let Some(rest) = entry.strip_prefix('*') {
        if rest.starts_with('.') {
            return Some(rest.to_string());
        }
        return Some(format!(".{rest}"));
    }
    if let Some(inner) = entry.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        && inner.parse::<Ipv6Addr>().is_ok()
    {
        return Some(inner.to_string());
    }
    Some(entry.to_string())
}

/// Discovers the Linux desktop proxy configuration (GNOME `gsettings`, falling back to
/// KDE `kioslaverc`).
///
/// Returns `None` immediately on non-Linux platforms, or on Linux when any standard proxy
/// environment variable (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, or lowercase variants)
/// is set and non-empty. Desktop queries are cached for 5 seconds.
#[cfg(not(target_os = "linux"))]
pub fn linux_desktop_proxy() -> Option<SystemProxy> {
    None
}

/// Discovers the Linux desktop proxy configuration (GNOME `gsettings`, falling back to
/// KDE `kioslaverc`).
///
/// Returns `None` immediately when any standard proxy environment variable (`HTTP_PROXY`,
/// `HTTPS_PROXY`, `ALL_PROXY`, or lowercase variants) is set and non-empty. Desktop
/// queries are cached for 5 seconds.
#[cfg(target_os = "linux")]
pub fn linux_desktop_proxy() -> Option<SystemProxy> {
    linux::linux_desktop_proxy_impl()
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{SystemProxy, detect_with, parse_gnome_gsettings_checked, parse_kde_kioslaverc};
    use std::io::Read as _;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const CACHE_TTL: Duration = Duration::from_secs(5);
    const GSETTINGS_TIMEOUT: Duration = Duration::from_millis(500);
    const GSETTINGS_POLL_INTERVAL: Duration = Duration::from_millis(10);
    const ENV_PROXY_KEYS: [&str; 6] = [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ];

    type CacheEntry = (Instant, Option<SystemProxy>);
    fn has_env_proxy() -> bool {
        ENV_PROXY_KEYS.iter().any(|key| {
            std::env::var_os(key).is_some_and(|val| !val.to_string_lossy().trim().is_empty())
        })
    }

    pub(super) fn linux_desktop_proxy_impl() -> Option<SystemProxy> {
        if has_env_proxy() {
            return None;
        }

        static CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();
        let mutex = CACHE.get_or_init(|| Mutex::new(None));
        let now = Instant::now();
        {
            let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((fetched_at, cached)) = &*guard
                && now.saturating_duration_since(*fetched_at) < CACHE_TTL
            {
                return cached.clone();
            }
        }

        let fresh = detect_linux_desktop_proxy();
        let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((Instant::now(), fresh.clone()));
        fresh
    }

    fn detect_linux_desktop_proxy() -> Option<SystemProxy> {
        detect_with(query_gnome_proxy, query_kde_proxy)
    }

    pub(super) fn run_command_with_timeout(mut cmd: Command, timeout: Duration) -> Option<String> {
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let start = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if start.elapsed() >= timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return None;
                    }
                    std::thread::sleep(GSETTINGS_POLL_INTERVAL);
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };

        if !status.success() {
            return None;
        }
        let mut buf = Vec::new();
        child.stdout.take()?.read_to_end(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    fn query_gnome_proxy() -> Option<Option<SystemProxy>> {
        let mut cmd = Command::new("gsettings");
        cmd.args(["list-recursively", "org.gnome.system.proxy"]);
        let stdout = run_command_with_timeout(cmd, GSETTINGS_TIMEOUT)?;
        parse_gnome_gsettings_checked(&stdout)
    }

    fn kioslaverc_path() -> Option<PathBuf> {
        let config_dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|home| home.join(".config"))
            })?;
        Some(config_dir.join("kioslaverc"))
    }

    fn query_kde_proxy() -> Option<SystemProxy> {
        let path = kioslaverc_path()?;
        let content = std::fs::read_to_string(path).ok()?;
        parse_kde_kioslaverc(&content)
    }
}

#[cfg(any(target_os = "linux", test))]
fn has_gnome_proxy_schema(output: &str) -> bool {
    output.lines().any(|raw_line| {
        let line = raw_line.trim();
        line.split_once(char::is_whitespace)
            .is_some_and(|(schema, _)| {
                schema == "org.gnome.system.proxy" || schema.starts_with("org.gnome.system.proxy.")
            })
    })
}

#[cfg(any(target_os = "linux", test))]
fn parse_gnome_gsettings_checked(output: &str) -> Option<Option<SystemProxy>> {
    if !has_gnome_proxy_schema(output) {
        return None;
    }
    Some(parse_gnome_gsettings(output))
}

#[cfg(any(target_os = "linux", test))]
fn detect_with<G, K>(query_gnome: G, query_kde: K) -> Option<SystemProxy>
where
    G: FnOnce() -> Option<Option<SystemProxy>>,
    K: FnOnce() -> Option<SystemProxy>,
{
    match query_gnome() {
        Some(gnome_proxy) => gnome_proxy,
        None => query_kde(),
    }
}

/// Parses output from `gsettings list-recursively org.gnome.system.proxy`.
pub fn parse_gnome_gsettings(output: &str) -> Option<SystemProxy> {
    let mut mode: Option<String> = None;
    let mut use_same_proxy = false;
    let mut ignore_hosts: Vec<String> = Vec::new();

    let mut http_host = String::new();
    let mut http_port: u16 = 0;
    let mut http_use_auth = false;
    let mut http_auth_user = String::new();
    let mut http_auth_pass = String::new();

    let mut https_host = String::new();
    let mut https_port: u16 = 0;

    let mut socks_host = String::new();
    let mut socks_port: u16 = 0;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((schema, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let rest = rest.trim_start();
        let Some((key, val)) = rest.split_once(char::is_whitespace) else {
            continue;
        };
        let val = val.trim();

        match (schema, key) {
            ("org.gnome.system.proxy", "mode") => {
                mode = Some(unquote_gvariant_str(val));
            }
            ("org.gnome.system.proxy", "use-same-proxy") => {
                use_same_proxy = val == "true";
            }
            ("org.gnome.system.proxy", "ignore-hosts") => {
                ignore_hosts = parse_gvariant_str_array(val);
            }
            ("org.gnome.system.proxy.http", "host") => {
                http_host = unquote_gvariant_str(val);
            }
            ("org.gnome.system.proxy.http", "port") => {
                http_port = parse_gvariant_port(val);
            }
            ("org.gnome.system.proxy.http", "use-authentication") => {
                http_use_auth = val == "true";
            }
            ("org.gnome.system.proxy.http", "authentication-user") => {
                http_auth_user = unquote_gvariant_str(val);
            }
            ("org.gnome.system.proxy.http", "authentication-password") => {
                http_auth_pass = unquote_gvariant_str(val);
            }
            ("org.gnome.system.proxy.https", "host") => {
                https_host = unquote_gvariant_str(val);
            }
            ("org.gnome.system.proxy.https", "port") => {
                https_port = parse_gvariant_port(val);
            }
            ("org.gnome.system.proxy.socks", "host") => {
                socks_host = unquote_gvariant_str(val);
            }
            ("org.gnome.system.proxy.socks", "port") => {
                socks_port = parse_gvariant_port(val);
            }
            _ => {}
        }
    }

    if mode.as_deref() != Some("manual") {
        return None;
    }

    let auth = http_use_auth.then_some((http_auth_user.as_str(), http_auth_pass.as_str()));
    let http = format_gnome_proxy(&http_host, http_port, "http", auth);
    let https = if use_same_proxy && http.is_some() {
        http.clone()
    } else {
        format_gnome_proxy(&https_host, https_port, "http", None)
    };
    let all = format_gnome_proxy(&socks_host, socks_port, "socks5h", None);

    let proxy = SystemProxy {
        http,
        https,
        all,
        no_proxy: ignore_hosts,
    };
    if proxy.is_empty() { None } else { Some(proxy) }
}

fn parse_gvariant_port(val: &str) -> u16 {
    let s = val.trim();
    let s = s
        .strip_prefix("int32 ")
        .or_else(|| s.strip_prefix("uint16 "))
        .unwrap_or(s)
        .trim();
    s.parse::<u16>().unwrap_or(0)
}

fn unquote_gvariant_str(val: &str) -> String {
    let s = val.trim();
    let (quote, inner) =
        if let Some(inner) = s.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
            ('\'', inner)
        } else if let Some(inner) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
            ('"', inner)
        } else {
            return s.to_string();
        };
    if !inner.contains('\\') {
        return inner.to_string();
    }
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some(next) if next == quote => out.push(next),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_gvariant_str_array(val: &str) -> Vec<String> {
    let s = val.trim();
    let s = s.strip_prefix("@as").map(str::trim_start).unwrap_or(s);
    let Some(inner) = s.strip_prefix('[').and_then(|r| r.strip_suffix(']')) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() || c == ',' {
            chars.next();
            continue;
        }
        if c == '\'' || c == '"' {
            let quote = c;
            chars.next();
            let mut item = String::new();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    match chars.next() {
                        Some('\\') => item.push('\\'),
                        Some(next) if next == quote => item.push(next),
                        Some('n') => item.push('\n'),
                        Some('t') => item.push('\t'),
                        Some('r') => item.push('\r'),
                        Some(other) => {
                            item.push('\\');
                            item.push(other);
                        }
                        None => item.push('\\'),
                    }
                } else if ch == quote {
                    break;
                } else {
                    item.push(ch);
                }
            }
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                items.push(trimmed.to_string());
            }
        } else {
            let mut item = String::new();
            while let Some(&ch) = chars.peek() {
                if ch == ',' {
                    break;
                }
                item.push(ch);
                chars.next();
            }
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                items.push(trimmed.to_string());
            }
        }
    }
    items
}

fn percent_encode_userinfo(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn host_has_port(host_part: &str) -> bool {
    if host_part.starts_with('[') {
        return host_part.contains("]:");
    }
    if host_part.parse::<Ipv6Addr>().is_ok() {
        return false;
    }
    if let Some((_, port)) = host_part.rsplit_once(':') {
        return !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn format_gnome_proxy(
    host: &str,
    port: u16,
    default_scheme: &str,
    auth: Option<(&str, &str)>,
) -> Option<String> {
    let host = host.trim();
    if host.is_empty() || port == 0 {
        return None;
    }
    let (scheme, raw_host) = match host.split_once("://") {
        Some((s, r)) if !s.trim().is_empty() => (s.trim().to_ascii_lowercase(), r.trim()),
        Some((_, r)) => (default_scheme.to_string(), r.trim()),
        None => (default_scheme.to_string(), host),
    };
    let raw_host = raw_host.trim_end_matches('/');
    if raw_host.is_empty() {
        return None;
    }

    let (existing_auth, host_part) = match raw_host.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, raw_host),
    };
    if host_part.is_empty() {
        return None;
    }

    let userinfo = match existing_auth {
        Some(u) => format!("{u}@"),
        None => match auth {
            Some((user, pass)) if !user.is_empty() || !pass.is_empty() => {
                if pass.is_empty() {
                    format!("{}@", percent_encode_userinfo(user))
                } else {
                    format!(
                        "{}:{}@",
                        percent_encode_userinfo(user),
                        percent_encode_userinfo(pass)
                    )
                }
            }
            _ => String::new(),
        },
    };

    let host_with_port = if host_has_port(host_part) {
        host_part.to_string()
    } else if host_part.parse::<Ipv6Addr>().is_ok() {
        format!("[{host_part}]:{port}")
    } else {
        format!("{host_part}:{port}")
    };

    Some(format!("{scheme}://{userinfo}{host_with_port}"))
}

/// Parses KDE `kioslaverc` contents for manual proxy configuration.
pub fn parse_kde_kioslaverc(content: &str) -> Option<SystemProxy> {
    let mut in_proxy_section = false;
    let mut proxy_type: Option<String> = None;
    let mut http_raw: Option<String> = None;
    let mut https_raw: Option<String> = None;
    let mut socks_raw: Option<String> = None;
    let mut no_proxy: Vec<String> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if in_proxy_section {
                break;
            }
            if line == "[Proxy Settings]" {
                in_proxy_section = true;
            }
            continue;
        }
        if !in_proxy_section {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "ProxyType" => proxy_type = Some(val.to_string()),
            "httpProxy" => http_raw = Some(val.to_string()),
            "httpsProxy" => https_raw = Some(val.to_string()),
            "socksProxy" => socks_raw = Some(val.to_string()),
            "NoProxyFor" => {
                no_proxy = val
                    .split([',', ';'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }

    if proxy_type.as_deref() != Some("1") {
        return None;
    }

    let http = http_raw
        .as_deref()
        .and_then(|v| parse_kde_proxy_value(v, "http"));
    let https = https_raw
        .as_deref()
        .and_then(|v| parse_kde_proxy_value(v, "http"));
    let all = socks_raw
        .as_deref()
        .and_then(|v| parse_kde_proxy_value(v, "socks5h"));

    let proxy = SystemProxy {
        http,
        https,
        all,
        no_proxy,
    };
    if proxy.is_empty() { None } else { Some(proxy) }
}

fn parse_kde_proxy_value(raw: &str, default_scheme: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (scheme, rest) = match raw.split_once("://") {
        Some((s, r)) => {
            let s_lower = s.trim().to_ascii_lowercase();
            let normalized = if s_lower.is_empty() {
                default_scheme.to_string()
            } else if s_lower == "socks" {
                "socks5h".to_string()
            } else {
                s_lower
            };
            (normalized, r.trim())
        }
        None => (default_scheme.to_string(), raw),
    };
    if rest.is_empty() {
        return None;
    }

    if let Some((host_part, port_part)) = rest.rsplit_once(char::is_whitespace) {
        let host = host_part.trim().trim_end_matches('/');
        let port_str = port_part.trim();
        if host.is_empty() {
            return None;
        }
        let Ok(port) = port_str.parse::<u16>() else {
            return None;
        };
        if port == 0 {
            return None;
        }
        let formatted_host = if host.parse::<Ipv6Addr>().is_ok() {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        return Some(format!("{scheme}://{formatted_host}:{port}"));
    }

    let host_port = rest.trim_end_matches('/');
    if host_port.is_empty() {
        return None;
    }
    if host_port.parse::<Ipv6Addr>().is_ok() {
        return Some(format!("{scheme}://[{host_port}]"));
    }
    Some(format!("{scheme}://{host_port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_manual_with_http_enabled_false_still_uses_http_proxy() {
        let out = "\
org.gnome.system.proxy autoconfig-url ''
org.gnome.system.proxy ignore-hosts ['localhost', '127.0.0.0/8', '::1']
org.gnome.system.proxy mode 'manual'
org.gnome.system.proxy use-same-proxy false
org.gnome.system.proxy.http authentication-password ''
org.gnome.system.proxy.http authentication-user ''
org.gnome.system.proxy.http enabled false
org.gnome.system.proxy.http host '127.0.0.1'
org.gnome.system.proxy.http port 7890
org.gnome.system.proxy.http use-authentication false
org.gnome.system.proxy.https host '127.0.0.1'
org.gnome.system.proxy.https port 7891
org.gnome.system.proxy.socks host ''
org.gnome.system.proxy.socks port 0
";
        let parsed = parse_gnome_gsettings(out).expect("manual mode should parse");
        assert_eq!(parsed.http.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(parsed.https.as_deref(), Some("http://127.0.0.1:7891"));
        assert_eq!(parsed.all, None);
        assert_eq!(parsed.no_proxy, vec!["localhost", "127.0.0.0/8", "::1"]);
        assert!(!parsed.is_empty());
    }

    #[test]
    fn gnome_none_and_auto_modes_return_none() {
        for mode in ["none", "auto"] {
            let out = format!(
                "\
org.gnome.system.proxy mode '{mode}'
org.gnome.system.proxy.http host '127.0.0.1'
org.gnome.system.proxy.http port 7890
"
            );
            assert_eq!(parse_gnome_gsettings(&out), None, "mode={mode}");
        }
    }

    #[test]
    fn gnome_use_same_proxy_socks_auth_ipv6_and_empty_ignore_hosts() {
        let out = "\
org.gnome.system.proxy ignore-hosts @as []
org.gnome.system.proxy mode 'manual'
org.gnome.system.proxy use-same-proxy true
org.gnome.system.proxy.http authentication-password 'p@ss:w/rd?a#b%c'
org.gnome.system.proxy.http authentication-user 'al:ice'
org.gnome.system.proxy.http enabled false
org.gnome.system.proxy.http host '::1'
org.gnome.system.proxy.http port 8080
org.gnome.system.proxy.http use-authentication true
org.gnome.system.proxy.https host ''
org.gnome.system.proxy.https port 0
org.gnome.system.proxy.socks host '2001:db8::1'
org.gnome.system.proxy.socks port 1080
";
        let parsed = parse_gnome_gsettings(out).expect("should parse");
        assert_eq!(
            parsed.http.as_deref(),
            Some("http://al%3Aice:p%40ss%3Aw%2Frd%3Fa%23b%25c@[::1]:8080")
        );
        assert_eq!(parsed.https, parsed.http);
        assert_eq!(parsed.all.as_deref(), Some("socks5h://[2001:db8::1]:1080"));
        assert!(parsed.no_proxy.is_empty());
        assert_eq!(parsed.no_proxy_csv(), None);
    }

    #[test]
    fn gnome_use_authentication_false_ignores_credentials() {
        let out = "\
org.gnome.system.proxy mode 'manual'
org.gnome.system.proxy.http authentication-password 'secret'
org.gnome.system.proxy.http authentication-user 'alice'
org.gnome.system.proxy.http host '127.0.0.1'
org.gnome.system.proxy.http port 8080
org.gnome.system.proxy.http use-authentication false
";
        let parsed = parse_gnome_gsettings(out).expect("should parse");
        assert_eq!(parsed.http.as_deref(), Some("http://127.0.0.1:8080"));
    }

    #[test]
    fn gnome_manual_with_all_empty_hosts_or_zero_ports_returns_none() {
        let out = "\
org.gnome.system.proxy mode 'manual'
org.gnome.system.proxy use-same-proxy true
org.gnome.system.proxy.http host ''
org.gnome.system.proxy.http port 8080
org.gnome.system.proxy.https host '127.0.0.1'
org.gnome.system.proxy.https port 0
";
        assert_eq!(parse_gnome_gsettings(out), None);
    }

    #[test]
    fn kde_kioslaverc_parses_space_and_colon_ports_and_isolates_sections() {
        let rc = "\
[$Version]
update_info=kioslave.upd:kde3/r1
httpProxy=http://should.not.be.read:9999

[Proxy Settings]
Authmode=0
NoProxyFor=localhost,127.0.0.1;192.168.*;<local>
ProxyType=1
httpProxy=http://127.0.0.1 7890
httpsProxy=127.0.0.1:7891
socksProxy=socks://127.0.0.1 1080

[Other Section]
ProxyType=0
httpProxy=http://other.section:1234
";
        let parsed = parse_kde_kioslaverc(rc).expect("ProxyType=1 should parse");
        assert_eq!(parsed.http.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(parsed.https.as_deref(), Some("http://127.0.0.1:7891"));
        assert_eq!(parsed.all.as_deref(), Some("socks5h://127.0.0.1:1080"));
        assert_eq!(
            parsed.no_proxy,
            vec!["localhost", "127.0.0.1", "192.168.*", "<local>"]
        );
        assert_eq!(
            parsed.no_proxy_csv().as_deref(),
            Some("localhost,127.0.0.1,192.168.0.0/16")
        );
    }

    #[test]
    fn kde_kioslaverc_non_manual_proxy_type_returns_none() {
        for proxy_type in ["0", "2", "3", "4"] {
            let rc = format!(
                "\
[Proxy Settings]
ProxyType={proxy_type}
httpProxy=http://127.0.0.1 7890
"
            );
            assert_eq!(parse_kde_kioslaverc(&rc), None, "ProxyType={proxy_type}");
        }
    }

    #[test]
    fn no_proxy_csv_normalizes_ipv4_wildcards_domains_and_skips_local() {
        let proxy = SystemProxy {
            http: Some("http://127.0.0.1:7890".into()),
            https: None,
            all: None,
            no_proxy: vec![
                " 127.* ".into(),
                "192.168.*".into(),
                "10.*".into(),
                "172.16.*".into(),
                "10.0.1.*".into(),
                "*domain.com".into(),
                "*.domain.com".into(),
                "localhost".into(),
                "::1".into(),
                "<local>".into(),
                "".into(),
                "   ".into(),
                "foo.*".into(),
                "256.*".into(),
                "127.0.0.0/8".into(),
                "*".into(),
            ],
        };
        assert_eq!(
            proxy.no_proxy_csv().as_deref(),
            Some(
                "127.0.0.0/8,192.168.0.0/16,10.0.0.0/8,172.16.0.0/16,10.0.1.0/24,.domain.com,.domain.com,localhost,::1,foo.*,256.*,127.0.0.0/8,*"
            )
        );

        let only_empty = SystemProxy {
            http: Some("http://127.0.0.1:7890".into()),
            https: None,
            all: None,
            no_proxy: vec!["".into(), "  ".into(), "<local>".into()],
        };
        assert_eq!(only_empty.no_proxy_csv(), None);
    }

    #[test]
    fn system_proxy_is_empty() {
        let empty = SystemProxy {
            http: None,
            https: None,
            all: None,
            no_proxy: vec!["localhost".into()],
        };
        assert!(empty.is_empty());

        let with_all = SystemProxy {
            http: None,
            https: None,
            all: Some("socks5h://127.0.0.1:1080".into()),
            no_proxy: Vec::new(),
        };
        assert!(!with_all.is_empty());
    }

    #[test]
    fn gnome_use_same_proxy_overrides_stale_https_config() {
        let out = "\
org.gnome.system.proxy mode 'manual'
org.gnome.system.proxy use-same-proxy true
org.gnome.system.proxy.http authentication-password 'secret'
org.gnome.system.proxy.http authentication-user 'alice'
org.gnome.system.proxy.http host '127.0.0.1'
org.gnome.system.proxy.http port 7890
org.gnome.system.proxy.http use-authentication true
org.gnome.system.proxy.https host 'stale.proxy.local'
org.gnome.system.proxy.https port 9999
";
        let parsed = parse_gnome_gsettings(out).expect("should parse");
        assert_eq!(
            parsed.http.as_deref(),
            Some("http://alice:secret@127.0.0.1:7890")
        );
        assert_eq!(parsed.https, parsed.http);
    }

    #[test]
    fn gnome_none_or_auto_with_schema_does_not_fallback_to_kde() {
        let kde_proxy = || {
            Some(SystemProxy {
                http: Some("http://kde.local:8080".into()),
                https: None,
                all: None,
                no_proxy: Vec::new(),
            })
        };

        for mode in ["none", "auto"] {
            let out = format!(
                "\
org.gnome.system.proxy mode '{mode}'
org.gnome.system.proxy.http host '127.0.0.1'
org.gnome.system.proxy.http port 7890
"
            );
            let mut kde_called = false;
            let resolved = detect_with(
                || parse_gnome_gsettings_checked(&out),
                || {
                    kde_called = true;
                    kde_proxy()
                },
            );
            assert_eq!(resolved, None, "mode={mode}");
            assert!(!kde_called, "mode={mode} should not fall back to KDE");
        }

        // Empty/missing GNOME output falls back to KDE.
        assert_eq!(
            detect_with(|| parse_gnome_gsettings_checked(""), kde_proxy),
            kde_proxy()
        );
        assert_eq!(detect_with(|| None, kde_proxy), kde_proxy());
    }

    #[test]
    fn system_proxy_debug_redacts_credentials() {
        let proxy = SystemProxy {
            http: Some("http://alice:s3cr3t@127.0.0.1:7890".into()),
            https: Some("https://bob:p%40ss@proxy.example.com:8443".into()),
            all: Some("socks5h://carol:pw@[::1]:1080".into()),
            no_proxy: vec!["localhost".into()],
        };
        let dbg = format!("{proxy:?}");
        for secret in ["alice", "s3cr3t", "bob", "p%40ss", "carol", "pw"] {
            assert!(!dbg.contains(secret), "debug output leaked {secret}: {dbg}");
        }
        assert!(dbg.contains("http://***@127.0.0.1:7890"), "{dbg}");
        assert!(dbg.contains("https://***@proxy.example.com:8443"), "{dbg}");
        assert!(dbg.contains("socks5h://***@[::1]:1080"), "{dbg}");

        let plain = SystemProxy {
            http: Some("http://127.0.0.1:7890".into()),
            https: None,
            all: None,
            no_proxy: Vec::new(),
        };
        let plain_dbg = format!("{plain:?}");
        assert!(plain_dbg.contains("http://127.0.0.1:7890"), "{plain_dbg}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn gsettings_timeout_helper_kills_slow_child() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 2"]);
        let start = std::time::Instant::now();
        let out = linux::run_command_with_timeout(cmd, std::time::Duration::from_millis(50));
        assert_eq!(out, None);
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }
}
