//! Resolve a `ModelRef` from the config into `ref_llm` Provider / Model values.

use ref_config::{Config, ProxyConfig};
use ref_llm::{ApiKind, Model, Provider, ProxySetting};
use ref_proto::{ContextUsage, ModelRef};
use serde_json::{Map, Value};
use std::time::Duration;

const DEFAULT_CONTEXT: u64 = 128_000;

const DEFAULT_CHUNK_TIMEOUT: Duration = Duration::from_secs(300);

/// Recursive object merge: objects merged key by key, everything else replaced.
fn deep_merge(base: &mut Map<String, Value>, overlay: &Map<String, Value>) {
    for (k, v) in overlay {
        match (base.get_mut(k), v) {
            (Some(Value::Object(b)), Value::Object(o)) => deep_merge(b, o),
            _ => {
                base.insert(k.clone(), v.clone());
            }
        }
    }
}

fn api_kind(api: Option<&str>, npm: Option<&str>) -> ApiKind {
    match api.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("chat" | "openai-chat" | "openai-compatible" | "completions" | "chat-completions") => {
            ApiKind::OpenAIChat
        }
        Some("responses" | "openai-responses" | "openai") => ApiKind::OpenAIResponses,
        Some("anthropic" | "messages" | "anthropic-messages") => ApiKind::Anthropic,
        _ => ApiKind::from_npm(npm),
    }
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.find(['/', '?', '#']).map_or(rest, |i| &rest[..i]);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    host.find(':')
        .map_or(host, |i| &host[..i])
        .to_ascii_lowercase()
}

pub(crate) const NO_MODEL_CONFIGURED: &str =
    "No model configured. Add a provider with models to your config (opencode.json / ref.json).";

/// Build Provider + Model for a session request.
pub(crate) fn resolve(
    cfg: &Config,
    r: &ModelRef,
    agent: Option<&str>,
) -> Result<(Provider, Model), String> {
    if r.provider.is_empty() || r.model.is_empty() {
        return Err(NO_MODEL_CONFIGURED.into());
    }
    let (p, m) = cfg
        .model(r)
        .ok_or_else(|| format!("Model {} is not configured.", r.key()))?;
    let api = api_kind(p.api.as_deref(), p.npm.as_deref());
    let base_url = p.base_url.clone().unwrap_or_default();
    let mut headers = p.headers.clone();
    headers.extend(m.headers.clone());
    let set_cache_key = p
        .options
        .get("setCacheKey")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            api == ApiKind::OpenAIResponses || host_of(&base_url) == "api.openai.com"
        });
    let chunk_timeout = p
        .options
        .get("chunkTimeout")
        .and_then(Value::as_u64)
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_CHUNK_TIMEOUT);
    let proxy = match &p.proxy {
        ProxyConfig::System => ProxySetting::System,
        ProxyConfig::Direct => ProxySetting::Direct,
        ProxyConfig::Custom(url) => ProxySetting::Custom(url.clone()),
        ProxyConfig::Invalid(reason) => ProxySetting::Invalid(reason.clone()),
    };
    let provider = Provider {
        id: p.id.clone(),
        api,
        base_url,
        api_key: p.api_key.clone(),
        headers,
        proxy,
        set_cache_key,
        chunk_timeout,
    };
    let ag = agent.and_then(|name| cfg.agents.get(name));
    let mut options = m.options.clone();
    if let Some(a) = ag {
        deep_merge(&mut options, &a.options);
    }
    if let Some(v) = r.variant.as_ref().and_then(|v| m.variants.get(v)) {
        deep_merge(&mut options, v);
    }
    let model = Model {
        id: m.id.clone(),
        context: if m.context > 0 {
            m.context
        } else {
            DEFAULT_CONTEXT
        },
        output: m.output,
        images: m.images,
        reasoning: m.reasoning,
        options,
        temperature: ag.and_then(|a| a.temperature).or(m.temperature),
        top_p: ag.and_then(|a| a.top_p).or(m.top_p),
    };
    Ok((provider, model))
}

/// Context window thresholds for a model (used = 0).
pub(crate) fn context_for(cfg: &Config, r: &ModelRef) -> ContextUsage {
    let (max, compact_at, threshold) = match cfg.model(r) {
        Some((_, m)) => (
            if m.context > 0 {
                m.context
            } else {
                DEFAULT_CONTEXT
            },
            m.compact_at,
            m.threshold,
        ),
        None => (DEFAULT_CONTEXT, None, None),
    };
    ContextUsage {
        used: 0,
        max,
        recommend: cfg.compaction.recommend_tokens(max, compact_at),
        auto: cfg.compaction.auto_tokens(max, threshold),
    }
}

/// Context thresholds for a model, with `used` carried over from the previous model.
pub fn context_keeping_used(cfg: &Config, r: &ModelRef, used: u64) -> ContextUsage {
    ContextUsage {
        used,
        ..context_for(cfg, r)
    }
}

/// Variant names of a model, sorted.
pub(crate) fn variants(cfg: &Config, r: &ModelRef) -> Vec<String> {
    cfg.model(r)
        .map(|(_, m)| m.variants.keys().cloned().collect())
        .unwrap_or_default()
}

/// Next variant in the cycle `None -> v0 -> v1 -> ... -> None`.
pub(crate) fn next_variant(list: &[String], cur: Option<&str>) -> Option<String> {
    match cur.and_then(|c| list.iter().position(|v| v == c)) {
        None => list.first().cloned(),
        Some(i) => list.get(i + 1).cloned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge() {
        let mut a = json!({"a": 1, "o": {"x": 1, "y": 2}})
            .as_object()
            .cloned()
            .unwrap();
        let b = json!({"b": 2, "o": {"y": 3}}).as_object().cloned().unwrap();
        deep_merge(&mut a, &b);
        assert_eq!(
            Value::Object(a),
            json!({"a": 1, "o": {"x": 1, "y": 3}, "b": 2})
        );
    }

    #[test]
    fn variant_cycle() {
        let l = vec!["high".to_string(), "low".to_string()];
        assert_eq!(next_variant(&l, None).as_deref(), Some("high"));
        assert_eq!(next_variant(&l, Some("high")).as_deref(), Some("low"));
        assert_eq!(next_variant(&l, Some("low")), None);
        assert_eq!(next_variant(&l, Some("gone")).as_deref(), Some("high"));
        assert_eq!(next_variant(&[], None), None);
    }

    #[test]
    fn api_kinds() {
        assert_eq!(
            api_kind(Some("chat"), Some("@ai-sdk/anthropic")),
            ApiKind::OpenAIChat
        );
        assert_eq!(
            api_kind(None, Some("@ai-sdk/anthropic")),
            ApiKind::Anthropic
        );
        assert_eq!(host_of("https://api.openai.com/v1"), "api.openai.com");
    }

    #[test]
    fn resolve_without_agent_skips_agent_options_and_sampling() {
        use ref_config::{AgentConfig, ModelConfig, ProviderConfig};
        use std::collections::BTreeMap;

        let mut variants = BTreeMap::new();
        variants.insert(
            "low".into(),
            json!({"reasoningEffort": "low"})
                .as_object()
                .cloned()
                .unwrap(),
        );
        let mut model_opts = Map::new();
        model_opts.insert("store".into(), json!(false));

        let mut models = BTreeMap::new();
        models.insert(
            "m".into(),
            ModelConfig {
                key: "m".into(),
                id: "m".into(),
                name: "M".into(),
                temperature: Some(0.2),
                top_p: Some(0.8),
                options: model_opts,
                variants,
                ..Default::default()
            },
        );

        let mut cfg = Config::default();
        cfg.providers.insert(
            "p".into(),
            ProviderConfig {
                id: "p".into(),
                name: "P".into(),
                models,
                ..Default::default()
            },
        );
        cfg.agents.insert(
            "build".into(),
            AgentConfig {
                name: "build".into(),
                temperature: Some(0.7),
                top_p: Some(0.95),
                options: json!({"reasoningEffort": "high", "agentOnly": true})
                    .as_object()
                    .cloned()
                    .unwrap(),
                ..Default::default()
            },
        );

        let plain = ModelRef::parse("p/m").unwrap();
        let (_, m_none) = resolve(&cfg, &plain, None).unwrap();
        assert_eq!(m_none.temperature, Some(0.2));
        assert_eq!(m_none.top_p, Some(0.8));
        assert_eq!(m_none.options.get("store"), Some(&json!(false)));
        assert!(!m_none.options.contains_key("reasoningEffort"));
        assert!(!m_none.options.contains_key("agentOnly"));

        let with_var = ModelRef::parse("p/m#low").unwrap();
        let (_, m_var) = resolve(&cfg, &with_var, None).unwrap();
        assert_eq!(m_var.options.get("reasoningEffort"), Some(&json!("low")));
        assert!(!m_var.options.contains_key("agentOnly"));

        let (_, m_agent) = resolve(&cfg, &plain, Some("build")).unwrap();
        assert_eq!(m_agent.temperature, Some(0.7));
        assert_eq!(m_agent.top_p, Some(0.95));
        assert_eq!(m_agent.options.get("reasoningEffort"), Some(&json!("high")));
        assert_eq!(m_agent.options.get("agentOnly"), Some(&json!(true)));
    }

    #[test]
    fn resolve_maps_provider_proxy_variants() {
        use ref_config::{ModelConfig, ProviderConfig};
        use std::collections::BTreeMap;

        for (cfg_proxy, expected) in [
            (ProxyConfig::System, ProxySetting::System),
            (ProxyConfig::Direct, ProxySetting::Direct),
            (
                ProxyConfig::Custom("socks5://127.0.0.1:1080".into()),
                ProxySetting::Custom("socks5://127.0.0.1:1080".into()),
            ),
            (
                ProxyConfig::Invalid("unsupported scheme".into()),
                ProxySetting::Invalid("unsupported scheme".into()),
            ),
        ] {
            let mut models = BTreeMap::new();
            models.insert(
                "m".into(),
                ModelConfig {
                    key: "m".into(),
                    id: "m".into(),
                    name: "M".into(),
                    ..Default::default()
                },
            );
            let mut cfg = Config::default();
            cfg.providers.insert(
                "p".into(),
                ProviderConfig {
                    id: "p".into(),
                    name: "P".into(),
                    proxy: cfg_proxy,
                    models,
                    ..Default::default()
                },
            );
            let (provider, _) = resolve(&cfg, &ModelRef::parse("p/m").unwrap(), None).unwrap();
            assert_eq!(provider.proxy, expected);
        }
    }
}
