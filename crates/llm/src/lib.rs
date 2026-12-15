//! Provider-neutral LLM streaming client.
//!
//! Supports OpenAI Chat Completions (and compatibles), OpenAI Responses and
//! Anthropic Messages APIs with SSE streaming.
//!
//! The public API in this file is a contract used by `ref-server`; keep it stable.

use ref_proto::{ImageData, Usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

mod anthropic;
mod chat;
mod error;
mod responses;
mod sse;
#[cfg(test)]
mod test_support;
mod util;

pub use error::{classify_http_error, is_context_overflow};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKind {
    /// `POST {base}/chat/completions`
    OpenAIChat,
    /// `POST {base}/responses`
    OpenAIResponses,
    /// `POST {base}/messages`
    Anthropic,
}

impl ApiKind {
    /// Map an opencode `npm` package name to an API kind.
    pub fn from_npm(npm: Option<&str>) -> ApiKind {
        match npm.unwrap_or("") {
            "@ai-sdk/anthropic" | "@ai-sdk/google-vertex/anthropic" => ApiKind::Anthropic,
            "@ai-sdk/openai" | "@ai-sdk/azure" => ApiKind::OpenAIResponses,
            _ => ApiKind::OpenAIChat,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum ProxySetting {
    #[default]
    System,
    Direct,
    Custom(String),
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct Provider {
    pub id: String,
    pub api: ApiKind,
    /// e.g. `https://api.openai.com/v1`, `https://api.anthropic.com/v1`
    pub base_url: String,
    pub api_key: Option<String>,
    /// Extra headers from provider options + model headers.
    pub headers: BTreeMap<String, String>,
    /// Per-provider outbound HTTP/SOCKS proxy setting.
    pub proxy: ProxySetting,
    /// Whether to send `prompt_cache_key` (OpenAI-ish). Default true for official OpenAI.
    pub set_cache_key: bool,
    /// Per-chunk idle timeout for the SSE stream.
    pub chunk_timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub id: String,
    /// Max context tokens (0 = unknown).
    pub context: u64,
    /// Max output tokens (0 = unknown -> provider default/32000).
    pub output: u64,
    pub images: bool,
    pub reasoning: bool,
    /// Merged opencode-style options: model.options deep-merged with the selected variant
    /// (camelCase keys like `reasoningEffort`, `reasoningSummary`, `textVerbosity`,
    /// `thinking: {type, budgetTokens}`, `include`, `store`, plus arbitrary passthrough keys).
    pub options: serde_json::Map<String, Value>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON schema (object).
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub enum UserContent {
    Text(String),
    Image(ImageData),
}

#[derive(Debug, Clone)]
pub enum AssistantBlock {
    Text(String),
    /// Reasoning text + opaque replay data captured from the provider
    /// (anthropic `{signature}` / `{redacted: data}`, responses `{item: <full reasoning item>}`,
    /// chat `{field: "reasoning_content"}`).
    Reasoning {
        text: String,
        provider_data: Option<Value>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: String,
        provider_data: Option<Value>,
    },
}

#[derive(Debug, Clone)]
pub enum ChatMessage {
    User(Vec<UserContent>),
    Assistant {
        blocks: Vec<AssistantBlock>,
        /// Provider + model that produced it. Reasoning provider_data is only replayed
        /// when this matches the current request's provider/model (otherwise reasoning
        /// is dropped or converted to plain text).
        origin: Option<(String, String)>,
    },
    ToolResult {
        call_id: String,
        name: String,
        content: String,
        images: Vec<ImageData>,
        is_error: bool,
    },
}

#[derive(Debug, Clone)]
pub struct Request {
    /// System prompt parts. Order them from most stable to least stable; the
    /// implementation places cache breakpoints accordingly.
    pub system: Vec<String>,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolDef>,
    /// Stable conversation id used for prompt cache affinity headers / `prompt_cache_key`.
    pub session_id: String,
}

#[derive(Debug, Clone)]
pub enum BlockKind {
    Text,
    Reasoning,
    ToolCall { id: String, name: String },
}

/// Streaming events. `index` identifies the block inside the assistant response and
/// matches the index in [`Response::blocks`].
#[derive(Debug, Clone)]
pub enum StreamEvent {
    BlockStart { index: usize, kind: BlockKind },
    Delta { index: usize, text: String },
    BlockEnd { index: usize },
    Usage(Usage),
}

#[derive(Debug, Clone)]
pub struct Response {
    pub blocks: Vec<AssistantBlock>,
    pub usage: Usage,
    /// Normalised: "stop" | "tool_calls" | "length" | "content_filter" | other raw value.
    pub stop_reason: String,
}

/// Server-provided retry delay hints broken down by extraction source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetryHints {
    /// Delay parsed from HTTP response headers (`retry-after-ms`, `retry-after`, `x-ratelimit-reset-*`).
    pub header: Option<Duration>,
    /// Delay parsed from structured JSON/SSE error payload fields.
    pub body_field: Option<Duration>,
    /// Delay extracted from free-form error message or plain-text body.
    pub text: Option<Duration>,
}

impl RetryHints {
    /// Highest-precedence hint (`header > body_field > text`).
    pub fn preferred(&self) -> Option<Duration> {
        self.header.or(self.body_field).or(self.text)
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct LlmError {
    pub message: String,
    pub status: Option<u16>,
    /// Retrying might help (network, 429, 5xx, overloaded, stream cut).
    pub retryable: bool,
    /// Server-provided retry hint (header > body_field > text precedence).
    pub retry_after: Option<Duration>,
    /// Individual server-provided retry hints by source.
    pub retry_hints: RetryHints,
    /// Prompt exceeded the context window.
    pub context_overflow: bool,
    /// Aborted by the cancellation token.
    pub cancelled: bool,
}

impl LlmError {
    pub fn cancelled() -> Self {
        LlmError {
            message: "aborted".into(),
            status: None,
            retryable: false,
            retry_after: None,
            retry_hints: RetryHints::default(),
            context_overflow: false,
            cancelled: true,
        }
    }
}

/// Time allowed to establish a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an idle pooled connection is kept.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

const MAX_CUSTOM_CLIENTS: usize = 32;

fn base_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .user_agent(format!("ref/{}", ref_proto::APP_VERSION))
}

fn apply_system_proxy(
    mut builder: reqwest::ClientBuilder,
    sys_proxy: &ref_sys::proxy::SystemProxy,
) -> reqwest::ClientBuilder {
    let no_proxy_csv = match sys_proxy.no_proxy_csv() {
        Some(csv) => format!("{csv},localhost,127.0.0.0/8,::1"),
        None => "localhost,127.0.0.0/8,::1".to_string(),
    };
    let no_proxy = reqwest::NoProxy::from_string(&no_proxy_csv);
    if let Some(url) = &sys_proxy.http {
        match reqwest::Proxy::http(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!("ignoring invalid system HTTP proxy: {}", e.without_url()),
        }
    }
    if let Some(url) = &sys_proxy.https {
        match reqwest::Proxy::https(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!("ignoring invalid system HTTPS proxy: {}", e.without_url()),
        }
    }
    if let Some(url) = &sys_proxy.all {
        match reqwest::Proxy::all(url) {
            Ok(p) => builder = builder.proxy(p.no_proxy(no_proxy.clone())),
            Err(e) => tracing::warn!("ignoring invalid system ALL proxy: {}", e.without_url()),
        }
    }
    builder
}

fn system_client() -> reqwest::Client {
    static SYSTEM: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    static DESKTOP_SYSTEM: std::sync::Mutex<
        Option<(ref_sys::proxy::SystemProxy, reqwest::Client)>,
    > = std::sync::Mutex::new(None);

    let Some(desktop) = ref_sys::proxy::linux_desktop_proxy() else {
        return SYSTEM
            .get_or_init(|| base_client_builder().build().expect("http client"))
            .clone();
    };

    let mut cache = DESKTOP_SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_proxy, client)) = &*cache
        && cached_proxy == &desktop
    {
        return client.clone();
    }
    let client = apply_system_proxy(base_client_builder(), &desktop)
        .build()
        .expect("http client");
    *cache = Some((desktop, client.clone()));
    client
}

fn direct_client() -> &'static reqwest::Client {
    static DIRECT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    DIRECT.get_or_init(|| {
        base_client_builder()
            .no_proxy()
            .build()
            .expect("http client")
    })
}

fn validate_proxy_url(raw: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|e| format!("invalid proxy URL: {e}"))?;
    if !matches!(
        url.scheme(),
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
    ) {
        return Err(format!("unsupported proxy scheme {:?}", url.scheme()));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("proxy URL must include a non-empty host".into());
    }
    Ok(url)
}

fn redact_proxy_url(url: &reqwest::Url) -> String {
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

/// Shared HTTP client (connection pooling) configured for `proxy`.
pub fn http_client_for(proxy: &ProxySetting) -> Result<reqwest::Client, LlmError> {
    match proxy {
        ProxySetting::System => Ok(system_client()),
        ProxySetting::Direct => Ok(direct_client().clone()),
        ProxySetting::Invalid(reason) => Err(LlmError::fatal(format!(
            "invalid proxy configuration: {reason}"
        ))),
        ProxySetting::Custom(raw) => {
            static CUSTOM_CLIENTS: std::sync::LazyLock<
                std::sync::Mutex<std::collections::VecDeque<(String, reqwest::Client)>>,
            > = std::sync::LazyLock::new(|| {
                std::sync::Mutex::new(std::collections::VecDeque::new())
            });

            let url = validate_proxy_url(raw).map_err(LlmError::fatal)?;
            let key = url.as_str().to_string();

            {
                let mut cache = CUSTOM_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
                    let entry = cache
                        .remove(pos)
                        .expect("position from iter().position() is in bounds");
                    let client = entry.1.clone();
                    cache.push_back(entry);
                    return Ok(client);
                }
            }

            let redacted = redact_proxy_url(&url);
            let req_proxy = reqwest::Proxy::all(url).map_err(|e| {
                LlmError::fatal(format!("invalid proxy {redacted}: {}", e.without_url()))
            })?;
            let client = base_client_builder()
                .no_proxy()
                .proxy(req_proxy)
                .build()
                .map_err(|e| {
                    LlmError::fatal(format!(
                        "failed to build HTTP client for proxy {redacted}: {}",
                        e.without_url()
                    ))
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
            cache.push_back((key, client.clone()));
            Ok(client)
        }
    }
}

/// Shared HTTP client (connection pooling) following the system proxy configuration.
pub fn http_client(_url: &str) -> reqwest::Client {
    system_client()
}

/// Stream one assistant turn. Calls `on_event` for every streaming event and
/// returns the assembled response. Never retries; the caller owns retry policy.
pub async fn stream(
    provider: &Provider,
    model: &Model,
    req: &Request,
    cancel: &CancellationToken,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<Response, LlmError> {
    match provider.api {
        ApiKind::OpenAIChat => chat::stream(provider, model, req, cancel, on_event).await,
        ApiKind::OpenAIResponses => responses::stream(provider, model, req, cancel, on_event).await,
        ApiKind::Anthropic => anthropic::stream(provider, model, req, cancel, on_event).await,
    }
}

/// Build the JSON request body without sending (for tests / debugging).
pub fn build_body(provider: &Provider, model: &Model, req: &Request) -> Result<Value, LlmError> {
    match provider.api {
        ApiKind::OpenAIChat => chat::build_body(provider, model, req),
        ApiKind::OpenAIResponses => responses::build_body(provider, model, req),
        ApiKind::Anthropic => anthropic::build_body(provider, model, req),
    }
}

#[cfg(test)]
mod tests {
    use super::{ProxySetting, http_client_for, redact_proxy_url, validate_proxy_url};

    #[test]
    fn validate_proxy_url_preserves_socks_dns_semantics() {
        for (raw, expected_scheme) in [
            ("http://127.0.0.1:8080", "http"),
            ("https://proxy.example.com:8443", "https"),
            ("socks4://127.0.0.1:1080", "socks4"),
            ("socks4a://127.0.0.1:1080", "socks4a"),
            ("socks5://127.0.0.1:1080", "socks5"),
            ("socks5h://127.0.0.1:1080", "socks5h"),
            ("SOCKS5://user:pass@[::1]:1080", "socks5"),
        ] {
            let parsed = validate_proxy_url(raw).expect(raw);
            assert_eq!(parsed.scheme(), expected_scheme, "{raw}");
            assert!(parsed.host_str().is_some(), "{raw}");
        }

        for bad in [
            "ftp://127.0.0.1:21",
            "http://",
            "socks5://",
            "127.0.0.1:1080",
            "http://127.0.0.1:99999",
        ] {
            assert!(validate_proxy_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn redact_proxy_url_hides_credentials() {
        let u = validate_proxy_url("socks5h://alice:s3cr3t@[::1]:1080").unwrap();
        let redacted = redact_proxy_url(&u);
        assert!(!redacted.contains("alice"));
        assert!(!redacted.contains("s3cr3t"));
        assert!(redacted.starts_with("socks5h://***:***@"));
    }

    #[test]
    fn http_client_for_handles_all_variants() {
        assert!(http_client_for(&ProxySetting::System).is_ok());
        assert!(http_client_for(&ProxySetting::Direct).is_ok());
        for raw in [
            "http://127.0.0.1:8080",
            "https://127.0.0.1:8443",
            "socks4://127.0.0.1:1080",
            "socks4a://127.0.0.1:1080",
            "socks5://127.0.0.1:1080",
            "socks5h://user:pass@[::1]:1080",
        ] {
            assert!(
                http_client_for(&ProxySetting::Custom(raw.into())).is_ok(),
                "{raw}"
            );
        }

        let err = http_client_for(&ProxySetting::Invalid("bad value".into())).unwrap_err();
        assert!(!err.retryable);
        assert!(err.message.contains("bad value"));

        let err = http_client_for(&ProxySetting::Custom(
            "ftp://alice:s3cr3t@127.0.0.1:21".into(),
        ))
        .unwrap_err();
        assert!(!err.retryable);
        assert!(!err.message.contains("s3cr3t"));
    }
}
