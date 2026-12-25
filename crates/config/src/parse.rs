//! Turning the merged JSON document into a typed [`Config`].

use crate::builtin;
use crate::load::{Accum, Ctx, KEY_AGENT, KEY_COMMAND, KEY_LEGACY_MODE, Layer, accumulate};
use crate::{
    AgentConfig, CommandConfig, CompactionConfig, Config, DEFAULT_AGENT, MODE_ALL, MODE_PRIMARY,
    MODE_SUBAGENT, McpConfig, ModelConfig, PermissionRules, ProviderConfig, ProxyConfig,
    UpdateCheckMode, UpdateConfig,
};
use ref_proto::ModelRef;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Default for `retry.max_delay`: the longest wait between two attempts, in seconds.
const DEFAULT_RETRY_MAX_DELAY_SECS: u64 = 600;

pub(crate) fn build(ctx: &mut Ctx, layers: &[Layer]) -> Config {
    let (merged, acc) = accumulate(ctx, layers);
    let Accum {
        permission,
        agent_permission,
        instructions,
        skills,
    } = acc;

    let mut cfg = Config {
        permission,
        instructions,
        skill_paths: skills,
        retry_max_delay: DEFAULT_RETRY_MAX_DELAY_SECS,
        images_auto_resize: true,
        ..Default::default()
    };

    if let Some(v) = merged.get("proxy") {
        cfg.proxy = parse_proxy(ctx, "proxy", v, None);
    }
    cfg.providers = providers(ctx, &merged, &cfg.proxy);
    cfg.model = model_ref(ctx, merged.get("model"), "model");
    cfg.small_model = model_ref(ctx, merged.get("small_model"), "small_model");
    cfg.delay = delay_list(ctx, merged.get("delay"), "delay");
    cfg.mcp = mcp(ctx, merged.get("mcp"));
    cfg.commands = commands(ctx, merged.get(KEY_COMMAND));
    cfg.compaction = compaction(ctx, merged.get("compaction"));
    if let Some(r) = merged.get("retry") {
        match r.get("max_delay").and_then(Value::as_f64) {
            Some(s) if s >= 0.0 => cfg.retry_max_delay = s as u64,
            Some(_) => ctx.warn("retry.max_delay must be >= 0"),
            None => {}
        }
        for (key, dst) in [
            ("respect_headers", &mut cfg.retry_respect_headers),
            ("respect_body_fields", &mut cfg.retry_respect_body_fields),
            ("parse_error_text", &mut cfg.retry_parse_error_text),
        ] {
            if let Some(v) = r.get(key) {
                match v.as_bool() {
                    Some(b) => *dst = b,
                    None => ctx.warn(format!("retry.{key} must be true or false")),
                }
            }
        }
    }
    if let Some(v) = merged.get("images").and_then(|i| i.get("auto_resize")) {
        match v.as_bool() {
            Some(b) => cfg.images_auto_resize = b,
            None => ctx.warn("images.auto_resize must be true or false"),
        }
    }
    cfg.tui = merged.get("tui").cloned().unwrap_or(Value::Null);
    cfg.update = update(ctx, merged.get("update"));
    cfg.agents = agents(ctx, &merged, agent_permission);
    builtin::tool_defaults(&mut cfg);

    cfg.default_agent = default_agent(ctx, &merged, &cfg.agents);
    cfg
}

/// The `default_agent` if it exists, else `build`, else the first visible non-subagent, else
/// any agent.
fn default_agent(
    ctx: &mut Ctx,
    merged: &Map<String, Value>,
    agents: &BTreeMap<String, AgentConfig>,
) -> String {
    let wanted = merged
        .get("default_agent")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_AGENT);
    if agents.contains_key(wanted) {
        return wanted.to_string();
    }
    if merged.contains_key("default_agent") {
        ctx.warn(format!("default_agent {wanted:?} not found"));
    }
    if agents.contains_key(DEFAULT_AGENT) {
        return DEFAULT_AGENT.into();
    }
    agents
        .values()
        .find(|a| a.mode != MODE_SUBAGENT && !a.hidden)
        .or_else(|| agents.values().next())
        .map(|a| a.name.clone())
        .unwrap_or_else(|| DEFAULT_AGENT.into())
}

fn model_ref(ctx: &mut Ctx, v: Option<&Value>, what: &str) -> Option<ModelRef> {
    match v? {
        Value::String(s) if s.trim().is_empty() => None,
        Value::String(s) => {
            let r = ModelRef::parse(s.trim());
            if r.is_none() {
                ctx.warn(format!(
                    "{what}: invalid model {s:?} (expected \"provider/model\")"
                ));
            }
            r
        }
        Value::Null => None,
        _ => {
            ctx.warn(format!("{what}: model must be a string"));
            None
        }
    }
}

fn str_map(ctx: &mut Ctx, v: Option<&Value>, what: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    match v {
        Some(Value::Object(m)) => {
            for (k, v) in m {
                match v {
                    Value::String(s) => {
                        out.insert(k.clone(), s.clone());
                    }
                    Value::Number(_) | Value::Bool(_) => {
                        out.insert(k.clone(), v.to_string());
                    }
                    _ => ctx.warn(format!("{what}.{k}: expected a string, number, or boolean")),
                }
            }
        }
        None | Some(Value::Null) => {}
        Some(_) => ctx.warn(format!("{what}: expected an object")),
    }
    out
}

/// The string items of a JSON array; non-string items warn and are skipped.
fn strings(ctx: &mut Ctx, items: &[Value], what: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(items.len());
    for (i, x) in items.iter().enumerate() {
        match x.as_str() {
            Some(s) => out.push(s.to_string()),
            None => ctx.warn(format!("{what}[{i}]: expected a string")),
        }
    }
    out
}

/// A positive number under an optional JSON value.
fn positive_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| *x > 0.0)
}

fn str_list(ctx: &mut Ctx, v: Option<&Value>, what: &str) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => strings(ctx, a, what),
        Some(Value::String(s)) => vec![s.clone()],
        None | Some(Value::Null) => vec![],
        Some(_) => {
            ctx.warn(format!("{what}: expected a string or array of strings"));
            vec![]
        }
    }
}

fn get_str(m: &Map<String, Value>, k: &str) -> Option<String> {
    m.get(k).and_then(Value::as_str).map(str::to_string)
}

fn delay_list(ctx: &mut Ctx, v: Option<&Value>, what: &str) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    match v {
        Some(Value::Object(m)) => {
            for (k, v) in m {
                match v.as_f64() {
                    Some(s) if s >= 0.0 => out.push((k.clone(), s)),
                    _ => ctx.warn(format!(
                        "{what}.{k}: expected a non-negative number of seconds"
                    )),
                }
            }
        }
        Some(Value::Number(n)) => match n.as_f64() {
            Some(s) if s >= 0.0 => out.push(("*".into(), s)),
            _ => ctx.warn(format!("{what}: expected a non-negative number of seconds")),
        },
        None | Some(Value::Null) => {}
        Some(_) => ctx.warn(format!(
            "{what}: expected an object {{\"tool-glob\": seconds}}"
        )),
    }
    out
}

fn compaction(ctx: &mut Ctx, v: Option<&Value>) -> CompactionConfig {
    let mut c = CompactionConfig::default();
    match v {
        Some(Value::Object(m)) => {
            if let Some(b) = m.get("auto").and_then(Value::as_bool) {
                c.auto = b;
            } else if let Some(val) = m.get("auto")
                && !val.is_null()
            {
                ctx.warn("compaction.auto: expected a boolean");
            }
            if let Some(val) = m.get("recommend").filter(|v| !v.is_null()) {
                match positive_f64(Some(val)) {
                    Some(x) => c.recommend = x,
                    None => ctx.warn("compaction.recommend: expected a positive number"),
                }
            }
            if let Some(val) = m.get("threshold").filter(|v| !v.is_null()) {
                match positive_f64(Some(val)) {
                    Some(x) => c.threshold = x,
                    None => ctx.warn("compaction.threshold: expected a positive number"),
                }
            }
        }
        None | Some(Value::Null) => {}
        Some(_) => ctx.warn("compaction: expected an object"),
    }
    c
}

fn update(ctx: &mut Ctx, v: Option<&Value>) -> UpdateConfig {
    let mut u = UpdateConfig::default();
    match v {
        Some(Value::Object(m)) => {
            if let Some(val) = m.get("check") {
                match val {
                    Value::Null => {}
                    Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                        "startup" => u.check = UpdateCheckMode::Startup,
                        "manual" => u.check = UpdateCheckMode::Manual,
                        "off" => u.check = UpdateCheckMode::Off,
                        _ => ctx.warn(r#"update.check: expected "startup", "manual", or "off""#),
                    },
                    _ => ctx.warn(r#"update.check: expected "startup", "manual", or "off""#),
                }
            }
            for (key, dst) in [
                ("prerelease", &mut u.prerelease),
                ("auto_download", &mut u.auto_download),
            ] {
                if let Some(val) = m.get(key)
                    && !val.is_null()
                {
                    match val.as_bool() {
                        Some(b) => *dst = b,
                        None => ctx.warn(format!("update.{key} must be true or false")),
                    }
                }
            }
        }
        None | Some(Value::Null) => {}
        Some(_) => ctx.warn("update: expected an object"),
    }
    u
}

// ---------------------------------------------------------------------------
// Providers
// ---------------------------------------------------------------------------

fn providers(
    ctx: &mut Ctx,
    merged: &Map<String, Value>,
    global_proxy: &ProxyConfig,
) -> BTreeMap<String, ProviderConfig> {
    let disabled = str_list(ctx, merged.get("disabled_providers"), "disabled_providers");
    let enabled = merged
        .get("enabled_providers")
        .map(|v| str_list(ctx, Some(v), "enabled_providers"));
    let allowed = |id: &str| {
        !disabled.iter().any(|d| d == id)
            && enabled.as_ref().is_none_or(|e| e.iter().any(|x| x == id))
    };
    let mut out = BTreeMap::new();
    match merged.get("provider") {
        Some(Value::Object(m)) => {
            for (id, p) in m {
                if !allowed(id) {
                    continue;
                }
                match p {
                    Value::Object(p) => {
                        out.insert(id.clone(), provider(ctx, id, p, global_proxy));
                    }
                    _ => ctx.warn(format!("provider.{id}: expected an object")),
                }
            }
        }
        None | Some(Value::Null) => {}
        Some(_) => ctx.warn("provider: expected an object"),
    }
    for (id, var, def) in builtin::catalog() {
        if out.contains_key(id) || !allowed(id) || ctx.env_nonempty(var).is_none() {
            continue;
        }
        let p = def.as_object().expect("catalog entries are objects");
        out.insert(id.to_string(), provider(ctx, id, p, global_proxy));
    }
    out
}

fn provider(
    ctx: &mut Ctx,
    id: &str,
    p: &Map<String, Value>,
    global_proxy: &ProxyConfig,
) -> ProviderConfig {
    let defaults = builtin::provider_defaults(id);
    let npm = get_str(p, "npm").or_else(|| defaults.map(|d| d.npm.to_string()));
    let mut base_url = None;
    let mut api = get_str(p, "api");
    // opencode/models.dev use `api` for the base URL.
    let is_url = api
        .as_deref()
        .is_some_and(|a| a.starts_with("http://") || a.starts_with("https://"));
    if is_url {
        base_url = api.take();
    }
    let mut env = str_list(ctx, p.get("env"), &format!("provider.{id}.env"));
    if env.is_empty()
        && let Some(d) = defaults
    {
        env.push(d.env.to_string());
    }
    let mut options = match p.get("options") {
        Some(Value::Object(o)) => o.clone(),
        None | Some(Value::Null) => Map::new(),
        Some(_) => {
            ctx.warn(format!("provider.{id}.options: expected an object"));
            Map::new()
        }
    };
    let mut api_key = None;
    let mut headers = BTreeMap::new();
    for k in ["baseURL", "baseUrl", "base_url"] {
        if let Some(v) = options.remove(k)
            && let Some(s) = v.as_str().filter(|s| !s.trim().is_empty())
        {
            base_url = Some(s.trim().to_string());
        }
    }
    for k in ["apiKey", "api_key"] {
        if let Some(v) = options.remove(k)
            && let Some(s) = v.as_str().filter(|s| !s.trim().is_empty())
        {
            api_key = Some(s.trim().to_string());
        }
    }
    if let Some(h) = options.remove("headers") {
        headers = str_map(ctx, Some(&h), &format!("provider.{id}.options.headers"));
    }
    let mut proxy = global_proxy.clone();
    if let Some(v) = options.remove("proxy") {
        proxy = parse_proxy(
            ctx,
            &format!("provider.{id}.options.proxy"),
            &v,
            Some(global_proxy),
        );
    }
    if base_url.is_none() {
        base_url = defaults.map(|d| d.base_url.to_string());
    }
    if api_key.is_none() {
        api_key = resolve_api_key(ctx, &env, npm.as_deref());
    }
    let models = provider_models(ctx, id, p);

    ProviderConfig {
        id: id.to_string(),
        name: get_str(p, "name").unwrap_or_else(|| id.to_string()),
        npm,
        api,
        base_url,
        api_key,
        env,
        headers,
        proxy,
        options,
        models,
    }
}

fn parse_proxy(ctx: &mut Ctx, what: &str, v: &Value, inherit: Option<&ProxyConfig>) -> ProxyConfig {
    match v {
        Value::Null => inherit.cloned().unwrap_or(ProxyConfig::System),
        Value::Bool(false) => ProxyConfig::Direct,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                inherit.cloned().unwrap_or(ProxyConfig::System)
            } else if let Some(base) = inherit
                && trimmed.eq_ignore_ascii_case("inherit")
            {
                base.clone()
            } else if trimmed.eq_ignore_ascii_case("system") {
                ProxyConfig::System
            } else if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("direct")
            {
                ProxyConfig::Direct
            } else {
                match validate_proxy_url(trimmed) {
                    Ok(()) => ProxyConfig::Custom(trimmed.to_string()),
                    Err(err) => {
                        ctx.warn(format!("{what}: {err}"));
                        ProxyConfig::Invalid(err)
                    }
                }
            }
        }
        _ => {
            let err = if inherit.is_some() {
                "expected a proxy URL string, \"inherit\", \"system\", \"none\", \"direct\", false, or null"
            } else {
                "expected a proxy URL string, \"system\", \"none\", \"direct\", false, or null"
            }
            .to_string();
            ctx.warn(format!("{what}: {err}"));
            ProxyConfig::Invalid(err)
        }
    }
}

fn validate_proxy_url(raw: &str) -> Result<(), String> {
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("proxy URL must not contain whitespace or control characters".into());
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(
            "proxy URL must include a scheme (http, https, socks4, socks4a, socks5, socks5h)"
                .into(),
        );
    };
    if scheme.is_empty()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Err("invalid proxy URL".into());
    }
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h" => {}
        _ => return Err(format!("unsupported proxy scheme {scheme:?}")),
    }
    let authority = rest.split_once(['/', '?', '#']).map_or(rest, |(a, _)| a);
    if authority.is_empty() {
        return Err("proxy URL must include a non-empty host".into());
    }
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return Err("proxy URL must include a non-empty host".into());
    }
    if host_port.starts_with('[') {
        let Some(end) = host_port.find(']') else {
            return Err("unclosed IPv6 host bracket in proxy URL".into());
        };
        let addr = &host_port[1..end];
        if addr.parse::<std::net::Ipv6Addr>().is_err() {
            return Err("invalid IPv6 host in proxy URL".into());
        }
        let after = &host_port[end + 1..];
        if !after.is_empty() {
            let Some(port) = after.strip_prefix(':') else {
                return Err("invalid host/port in proxy URL".into());
            };
            validate_proxy_port(port)?;
        }
    } else {
        if host_port.contains('[') || host_port.contains(']') {
            return Err("invalid host brackets in proxy URL".into());
        }
        let (host, port_opt) = match host_port.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        };
        if host.is_empty() {
            return Err("proxy URL must include a non-empty host".into());
        }
        if host.bytes().any(|b| {
            matches!(
                b,
                b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`' | b'\\'
            )
        }) {
            return Err("invalid character in proxy URL host".into());
        }
        if let Some(port) = port_opt {
            validate_proxy_port(port)?;
        }
    }
    Ok(())
}

fn validate_proxy_port(port: &str) -> Result<(), String> {
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err()
    {
        return Err("invalid port in proxy URL".into());
    }
    Ok(())
}

/// The API key from the first non-empty env var of `env`, then the SDK's conventional one.
fn resolve_api_key(ctx: &Ctx, env: &[String], npm: Option<&str>) -> Option<String> {
    let conventional = npm.and_then(builtin::env_for_npm);
    env.iter()
        .map(String::as_str)
        .chain(conventional)
        .find_map(|v| ctx.env_nonempty(v))
}

/// The enabled models of a provider after `whitelist` / `blacklist` filtering.
fn provider_models(
    ctx: &mut Ctx,
    id: &str,
    p: &Map<String, Value>,
) -> BTreeMap<String, ModelConfig> {
    let whitelist = str_list(ctx, p.get("whitelist"), &format!("provider.{id}.whitelist"));
    let blacklist = str_list(ctx, p.get("blacklist"), &format!("provider.{id}.blacklist"));
    let mut models = BTreeMap::new();
    match p.get("models") {
        Some(Value::Object(ms)) => {
            for (key, m) in ms {
                let not_whitelisted = !whitelist.is_empty() && !whitelist.contains(key);
                let blacklisted = blacklist.contains(key);
                if not_whitelisted || blacklisted {
                    continue;
                }
                match m {
                    Value::Object(m) => {
                        if m.get("disabled").and_then(Value::as_bool) == Some(true) {
                            continue;
                        }
                        models.insert(key.clone(), model(ctx, id, key, m));
                    }
                    Value::Null => {
                        models.insert(key.clone(), model(ctx, id, key, &Map::new()));
                    }
                    _ => ctx.warn(format!("provider.{id}.models.{key}: expected an object")),
                }
            }
        }
        None | Some(Value::Null) => {}
        Some(_) => ctx.warn(format!("provider.{id}.models: expected an object")),
    }
    models
}

fn model(ctx: &mut Ctx, provider_id: &str, key: &str, m: &Map<String, Value>) -> ModelConfig {
    let what = format!("provider.{provider_id}.models.{key}");
    let limit = m.get("limit");
    let lim = |k: &str| limit.and_then(|l| l.get(k)).and_then(Value::as_u64);
    let images = m
        .get("attachment")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || m.get("modalities")
            .and_then(|x| x.get("input"))
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|x| x.as_str() == Some("image")));
    let flag = |k: &str| m.get(k).and_then(Value::as_bool).unwrap_or(false);
    let mut variants = BTreeMap::new();
    match m.get("variants") {
        Some(Value::Object(vs)) => {
            for (name, v) in vs {
                let Some(mut o) = v.as_object().cloned() else {
                    ctx.warn(format!("{what}.variants.{name}: expected an object"));
                    continue;
                };
                if o.remove("disabled").and_then(|d| d.as_bool()) == Some(true) {
                    continue;
                }
                variants.insert(name.clone(), o);
            }
        }
        None | Some(Value::Null) => {}
        Some(_) => ctx.warn(format!("{what}.variants: expected an object")),
    }
    let threshold = match limit.and_then(|l| l.get("threshold")) {
        Some(val) if !val.is_null() => match positive_f64(Some(val)) {
            Some(x) => Some(x),
            None => {
                ctx.warn(format!(
                    "{what}.limit.threshold: expected a positive number"
                ));
                None
            }
        },
        _ => None,
    };
    let options = match m.get("options") {
        Some(Value::Object(o)) => o.clone(),
        None | Some(Value::Null) => Map::new(),
        Some(_) => {
            ctx.warn(format!("{what}.options: expected an object"));
            Map::new()
        }
    };
    ModelConfig {
        key: key.to_string(),
        id: get_str(m, "id")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| key.to_string()),
        name: get_str(m, "name")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| key.to_string()),
        context: lim("context").unwrap_or(0),
        output: lim("output").unwrap_or(0),
        input: lim("input").unwrap_or(0),
        images,
        reasoning: flag("reasoning") || flag("thinking"),
        // opencode's `temperature: true` is a capability flag; only numbers set a value.
        temperature: m.get("temperature").and_then(Value::as_f64),
        top_p: m.get("top_p").and_then(Value::as_f64),
        headers: str_map(ctx, m.get("headers"), &format!("{what}.headers")),
        options,
        variants,
        compact_at: lim("compact"),
        threshold,
    }
}

// ---------------------------------------------------------------------------
// MCP, commands
// ---------------------------------------------------------------------------

fn mcp(ctx: &mut Ctx, v: Option<&Value>) -> BTreeMap<String, McpConfig> {
    let mut out = BTreeMap::new();
    let Some(Value::Object(m)) = v else {
        return out;
    };
    for (name, s) in m {
        let Value::Object(s) = s else {
            ctx.warn(format!("mcp.{name}: expected an object"));
            continue;
        };
        let ty = get_str(s, "type").unwrap_or_else(|| {
            if s.contains_key("url") {
                "remote".into()
            } else if s.contains_key("command") {
                "local".into()
            } else {
                String::new()
            }
        });
        let server = match ty.as_str() {
            "local" | "stdio" => local_mcp(ctx, name, s),
            "remote" | "http" | "sse" | "streamable-http" => remote_mcp(ctx, name, s),
            "" => {
                // Only `{enabled: ..}` toggles (for servers defined elsewhere) are silently ignored.
                if s.keys().any(|k| k != "enabled") {
                    ctx.warn(format!("mcp.{name}: missing `type` (local/remote)"));
                }
                None
            }
            t => {
                ctx.warn(format!("mcp.{name}: unknown type {t:?}"));
                None
            }
        };
        if let Some(server) = server {
            out.insert(name.clone(), server);
        }
    }
    out
}

/// `enabled` (default true) and `timeout` in ms of an MCP server entry.
fn mcp_common(s: &Map<String, Value>) -> (bool, Option<u64>) {
    let enabled = s.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let timeout_ms = s.get("timeout").and_then(Value::as_u64).filter(|t| *t > 0);
    (enabled, timeout_ms)
}

fn local_mcp(ctx: &mut Ctx, name: &str, s: &Map<String, Value>) -> Option<McpConfig> {
    let (enabled, timeout_ms) = mcp_common(s);
    let command = match s.get("command") {
        Some(Value::Array(a)) => strings(ctx, a, &format!("mcp.{name}.command")),
        Some(Value::String(c)) => {
            let mut v: Vec<String> = c.split_whitespace().map(str::to_string).collect();
            if let Some(Value::Array(args)) = s.get("args") {
                v.extend(strings(ctx, args, &format!("mcp.{name}.args")));
            } else if let Some(args) = s.get("args")
                && !args.is_null()
            {
                ctx.warn(format!("mcp.{name}.args: expected an array of strings"));
            }
            v
        }
        None | Some(Value::Null) => Vec::new(),
        Some(_) => {
            ctx.warn(format!(
                "mcp.{name}.command: expected a string or array of strings"
            ));
            Vec::new()
        }
    };
    if command.is_empty() {
        ctx.warn(format!(
            "mcp.{name}: local server requires a non-empty `command`"
        ));
        return None;
    }
    Some(McpConfig::Local {
        command,
        environment: str_map(
            ctx,
            s.get("environment").or_else(|| s.get("env")),
            &format!("mcp.{name}.environment"),
        ),
        cwd: get_str(s, "cwd"),
        enabled,
        timeout_ms,
    })
}

fn remote_mcp(ctx: &mut Ctx, name: &str, s: &Map<String, Value>) -> Option<McpConfig> {
    let (enabled, timeout_ms) = mcp_common(s);
    let Some(url) = get_str(s, "url").filter(|u| !u.is_empty()) else {
        ctx.warn(format!("mcp.{name}: remote server requires `url`"));
        return None;
    };
    Some(McpConfig::Remote {
        url,
        headers: str_map(ctx, s.get("headers"), &format!("mcp.{name}.headers")),
        enabled,
        timeout_ms,
    })
}

fn commands(ctx: &mut Ctx, v: Option<&Value>) -> BTreeMap<String, CommandConfig> {
    let mut out = BTreeMap::new();
    let Some(Value::Object(m)) = v else {
        return out;
    };
    for (name, c) in m {
        let Value::Object(c) = c else {
            ctx.warn(format!("command.{name}: expected an object"));
            continue;
        };
        let Some(template) = get_str(c, "template") else {
            ctx.warn(format!("command.{name}: missing `template`"));
            continue;
        };
        let model = model_ref(ctx, c.get("model"), &format!("command.{name}"));
        out.insert(
            name.clone(),
            CommandConfig {
                name: name.clone(),
                template,
                description: get_str(c, "description").unwrap_or_default(),
                agent: get_str(c, "agent").filter(|s| !s.is_empty()),
                model,
            },
        );
    }
    out
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

const AGENT_KEYS: &[&str] = &[
    "name",
    "description",
    "display_description",
    "prompt",
    "model",
    "variant",
    "temperature",
    "top_p",
    "options",
    "permission",
    "tools",
    "disable",
    "disabled",
    "mode",
    "hidden",
    "color",
    "creatable",
    "can_spawn",
    "spawn",
    "delay",
    "steps",
    "maxSteps",
    "$schema",
];

fn agents(
    ctx: &mut Ctx,
    merged: &Map<String, Value>,
    mut perms: BTreeMap<String, PermissionRules>,
) -> BTreeMap<String, AgentConfig> {
    let mut out: BTreeMap<String, AgentConfig> = builtin::agents()
        .into_iter()
        .map(|a| (a.name.clone(), a))
        .collect();
    for key in [KEY_LEGACY_MODE, KEY_AGENT] {
        let Some(v) = merged.get(key) else { continue };
        let Value::Object(m) = v else {
            ctx.warn(format!("{key}: expected an object"));
            continue;
        };
        for (name, a) in m {
            let Value::Object(a) = a else {
                ctx.warn(format!("{key}.{name}: expected an object"));
                continue;
            };
            let disable = a
                .get("disable")
                .or_else(|| a.get("disabled"))
                .and_then(Value::as_bool)
                == Some(true);
            if disable {
                out.remove(name);
                continue;
            }
            let entry = out.entry(name.clone()).or_insert_with(|| AgentConfig {
                name: name.clone(),
                creatable: true,
                can_spawn: false,
                mode: MODE_ALL.into(),
                ..Default::default()
            });
            apply_agent(ctx, entry, a, &format!("{key}.{name}"));
            if key == KEY_LEGACY_MODE {
                entry.mode = MODE_PRIMARY.into();
            }
        }
    }
    for (name, a) in out.iter_mut() {
        if let Some(r) = perms.remove(name) {
            a.permission.extend(r);
        }
    }
    out
}

fn apply_agent(ctx: &mut Ctx, a: &mut AgentConfig, m: &Map<String, Value>, what: &str) {
    if let Some(s) = get_str(m, "description") {
        a.description = s;
    }
    if let Some(s) = get_str(m, "display_description") {
        a.display_description = Some(s).filter(|s| !s.trim().is_empty());
    }
    if let Some(s) = get_str(m, "prompt") {
        a.prompt = s;
    }
    if m.contains_key("model") {
        a.model = model_ref(ctx, m.get("model"), what);
    }
    if let Some(s) = get_str(m, "variant") {
        a.variant = Some(s).filter(|s| !s.is_empty());
    }
    if let Some(x) = m.get("temperature").and_then(Value::as_f64) {
        a.temperature = Some(x);
    }
    if let Some(x) = m.get("top_p").and_then(Value::as_f64) {
        a.top_p = Some(x);
    }
    match m.get("options") {
        Some(Value::Object(o)) => crate::load::deep_merge(&mut a.options, o),
        None | Some(Value::Null) => {}
        Some(_) => ctx.warn(format!("{what}.options: expected an object")),
    }
    for (k, v) in m {
        if !AGENT_KEYS.contains(&k.as_str()) {
            a.options.insert(k.clone(), v.clone());
        }
    }
    if let Some(s) = get_str(m, "mode") {
        a.mode = s;
    }
    if let Some(b) = m.get("hidden").and_then(Value::as_bool) {
        a.hidden = b;
    }
    if let Some(s) = get_str(m, "color") {
        a.color = Some(s);
    }
    if let Some(b) = m.get("creatable").and_then(Value::as_bool) {
        a.creatable = b;
    }
    if let Some(b) = m
        .get("can_spawn")
        .or_else(|| m.get("spawn"))
        .and_then(Value::as_bool)
    {
        a.can_spawn = b;
    }
    if m.contains_key("delay") {
        let d = delay_list(ctx, m.get("delay"), &format!("{what}.delay"));
        // Later keys win in `delay_for`, so appending keeps override semantics.
        for (k, v) in d {
            a.delay.retain(|(x, _)| x != &k);
            a.delay.push((k, v));
        }
    }
}
