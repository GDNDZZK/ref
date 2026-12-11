//! The mock "LLM": a loopback HTTP server that speaks OpenAI Chat Completions streaming, so
//! the real `ref-llm` client, retry logic and tool loop run against scripted answers.

use super::attempts::Attempts;
use super::script::{Ctx, HttpError, Pace, Round, Step, Task, analyze, select};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const CHAT_PATH: &str = "/chat/completions";
const SESSION_HEADER: &str = "x-session-id";
/// End of the HTTP header block.
const HEADER_END: &[u8] = b"\r\n\r\n";
/// Bytes read from the socket at a time.
const READ_CHUNK: usize = 8192;
const HTTP_OK: u16 = 200;
const HTTP_NOT_FOUND: u16 = 404;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 64 << 20;
/// Rough size of a token in request text, to report plausible usage.
const CHARS_PER_TOKEN: usize = 4;
const MIN_PROMPT_TOKENS: u64 = 200;
/// Added to the estimate so that even an empty round reports a completion token.
const MIN_COMPLETION_TOKENS: u64 = 1;
/// Share of the prompt the provider reports as served from its cache.
const CACHED_SHARE: f64 = 0.7;
/// Context fill reported by `Round::fill_context`; above the automatic compaction threshold.
const FILLED_CONTEXT: f64 = 0.95;
const SUMMARY_TEXT: &str = "## Goal\n- Explore the mock backend with the user.\n\n## Accomplished\n- Ran several mock scripts and their tools in the sample workspace.\n\n## Next steps\n1. Continue with whatever the user asks next.\n\n## Relevant files\n- `src/parser.rs`: the file the demo edits.";
const SUMMARY_DELAY_MS: u64 = 2500;
const TITLE_WORDS: usize = 6;
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

pub struct LlmServer {
    pub port: u16,
}

pub async fn start() -> std::io::Result<LlmServer> {
    let listener = TcpListener::bind((ref_proto::LOOPBACK_V4, 0)).await?;
    let port = listener.local_addr()?.port();
    let attempts: Arc<Attempts> = Arc::default();
    tokio::spawn(async move {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    // Typically out of file descriptors: wait instead of spinning.
                    tracing::warn!("mock llm accept failed: {e}");
                    tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                    continue;
                }
            };
            let attempts = attempts.clone();
            tokio::spawn(async move {
                if let Err(e) = serve(stream, &attempts).await {
                    tracing::debug!("mock llm connection ended: {e}");
                }
            });
        }
    });
    Ok(LlmServer { port })
}

#[derive(Debug)]
struct HttpRequest {
    path: String,
    session_id: String,
    body: Value,
}

async fn read_request(stream: &mut TcpStream) -> std::io::Result<HttpRequest> {
    let invalid = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    let mut buf = Vec::new();
    let mut chunk = [0u8; READ_CHUNK];
    let header_end = loop {
        if let Some(i) = buf.windows(HEADER_END.len()).position(|w| w == HEADER_END) {
            break i;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err(invalid("headers too large"));
        }
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(invalid("connection closed"));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let path = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("")
        .to_string();
    let header = |name: &str| {
        head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_string())
        })
    };
    let length: usize = header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if length > MAX_BODY_BYTES {
        return Err(invalid("body too large"));
    }
    let body_start = header_end + HEADER_END.len();
    while buf.len() < body_start + length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Err(invalid("connection closed"));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = serde_json::from_slice(&buf[body_start..body_start + length])
        .map_err(|_| invalid("body is not JSON"))?;
    Ok(HttpRequest {
        path,
        session_id: header(SESSION_HEADER).unwrap_or_default(),
        body,
    })
}

async fn serve(mut stream: TcpStream, attempts: &Attempts) -> std::io::Result<()> {
    let req = read_request(&mut stream).await?;
    if !req.path.ends_with(CHAT_PATH) {
        return write_error(&mut stream, HTTP_NOT_FOUND, "unknown path").await;
    }
    let message_count = req.body["messages"].as_array().map_or(0, Vec::len);
    let attempt = attempts.count(&req.session_id, message_count);
    let model = req.body["model"].as_str().unwrap_or("").to_string();
    let prompt_tokens = estimate_tokens(&req.body);
    match analyze(&req.body, &req.session_id, attempt) {
        Task::Title(text) => {
            let round = Round::new().raw_tool(
                crate::title::TITLE_TOOL_NAME,
                json!({ "title": format_mock_title(&text) }),
            );
            stream_round(&mut stream, round, Pace::NORMAL, prompt_tokens).await
        }
        Task::Summary => {
            let round = Round::new().pause(SUMMARY_DELAY_MS).text(SUMMARY_TEXT);
            stream_round(&mut stream, round, Pace::MEDIUM, prompt_tokens).await
        }
        Task::Reply(ctx) => {
            let answered = reply(&mut stream, &ctx, &model, prompt_tokens).await?;
            if answered {
                attempts.forget(&req.session_id, message_count);
            }
            Ok(())
        }
    }
}

async fn reply(
    stream: &mut TcpStream,
    ctx: &Ctx,
    model: &str,
    prompt_tokens: u64,
) -> std::io::Result<bool> {
    let script = select(&ctx.prompt, &ctx.root_prompt);
    let round = (script.play)(ctx);
    let prompt_tokens = if round.fill_context {
        super::config::context_window(model)
            .map_or(prompt_tokens, |w| (w as f64 * FILLED_CONTEXT) as u64)
    } else {
        prompt_tokens
    };
    if round.reset {
        // A zero linger time makes closing the socket send a reset instead of a clean end.
        stream.set_zero_linger()?;
        return Ok(false);
    }
    if let Some(HttpError { status, message }) = &round.error {
        write_error(stream, *status, message).await?;
        return Ok(false);
    }
    stream_round(stream, round, script.pace, prompt_tokens).await?;
    Ok(true)
}

fn estimate_tokens(body: &Value) -> u64 {
    ((body.to_string().len() / CHARS_PER_TOKEN) as u64).max(MIN_PROMPT_TOKENS)
}

/// Produce a clean session title in mock mode: map scripted child-session prompts to readable
/// task titles, strip `orchestrate`/`orchestrate-long` trigger prefixes when followed by a task
/// description, and otherwise take the first `TITLE_WORDS` words.
fn format_mock_title(text: &str) -> String {
    let trimmed = text.trim();
    let first = trimmed
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
        .to_ascii_lowercase();
    let mapped = match first.as_str() {
        "orch-scout" | "orch-long-scout" => Some("Find parser bug"),
        "orch-fixer" | "orch-long-fixer" => Some("Fix off-by-one bug"),
        "orch-tester" | "orch-long-tester" => Some("Test parser fix"),
        "orch-docs" | "orch-long-docs" => Some("Update changelog docs"),
        "orch-review" | "orch-long-review" => Some("Review parser fix"),
        "peer-child" => Some("Check helper task"),
        _ => None,
    };
    if let Some(title) = mapped {
        return title.to_string();
    }
    let strip_prefix = matches!(first.as_str(), "orchestrate" | "orchestrate-long");
    let body = if strip_prefix {
        trimmed
            .split_once(char::is_whitespace)
            .map(|(_, rest)| rest.trim())
            .filter(|rest| !rest.is_empty())
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let words: Vec<&str> = body.split_whitespace().take(TITLE_WORDS).collect();
    let joined = words.join(" ");
    if strip_prefix && body != trimmed {
        capitalize_first(&joined)
    } else {
        joined
    }
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

async fn write_error(stream: &mut TcpStream, status: u16, message: &str) -> std::io::Result<()> {
    let body = json!({"error": {"message": message}}).to_string();
    let head = format!(
        "HTTP/1.1 {status} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await
}

/// One server-sent event with a chat-completions chunk.
fn event(value: Value) -> String {
    format!("data: {value}\n\n")
}

fn delta(delta: Value) -> String {
    event(json!({"choices": [{"index": 0, "delta": delta, "finish_reason": null}]}))
}

/// `text` in pieces of `pace.chars` characters.
fn pieces(text: &str, pace: Pace) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(pace.chars.max(1))
        .map(|c| c.iter().collect())
        .collect()
}

struct Out<'a> {
    stream: &'a mut TcpStream,
}

impl Out<'_> {
    async fn send(&mut self, sse: String) -> std::io::Result<()> {
        self.stream.write_all(sse.as_bytes()).await?;
        self.stream.flush().await
    }

    /// Streams the pieces as deltas built by `make`, pausing between them.
    async fn pieces(
        &mut self,
        text: &str,
        pace: Pace,
        make: impl Fn(&str) -> Value,
    ) -> std::io::Result<()> {
        for piece in pieces(text, pace) {
            self.send(delta(make(&piece))).await?;
            tokio::time::sleep(Duration::from_millis(pace.every_ms)).await;
        }
        Ok(())
    }
}

async fn stream_round(
    stream: &mut TcpStream,
    round: Round,
    pace: Pace,
    prompt_tokens: u64,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {HTTP_OK} OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await?;
    let mut out = Out { stream };
    out.send(delta(json!({"role": "assistant"}))).await?;
    let mut generated = 0usize;
    let mut tool_calls = 0usize;
    for step in &round.steps {
        match step {
            Step::Reasoning(text) => {
                generated += text.len();
                let make = |p: &str| json!({"reasoning_content": p});
                out.pieces(text, pace, make).await?;
            }
            Step::Text(text) => {
                generated += text.len();
                out.pieces(text, pace, |p| json!({"content": p})).await?;
            }
            Step::Tool(call) => {
                let index = tool_calls;
                tool_calls += 1;
                let id = format!("call_{}", crate::util::random_hex(6));
                let start = json!({"tool_calls": [{"index": index, "id": id, "type": "function",
                    "function": {"name": call.name, "arguments": ""}}]});
                out.send(delta(start)).await?;
                let arguments = call.raw_arguments();
                generated += arguments.len();
                let make = |p: &str| json!({"tool_calls": [{"index": index, "function": {"arguments": p}}]});
                out.pieces(&arguments, pace, make).await?;
            }
            Step::Pause(ms) => tokio::time::sleep(Duration::from_millis(*ms)).await,
        }
    }
    let reason = if tool_calls > 0 { "tool_calls" } else { "stop" };
    let finish = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": reason}]});
    out.send(event(finish)).await?;
    let cached = (prompt_tokens as f64 * CACHED_SHARE) as u64;
    let usage = json!({"choices": [], "usage": {
        "prompt_tokens": prompt_tokens,
        "completion_tokens": (generated / CHARS_PER_TOKEN) as u64 + MIN_COMPLETION_TOKENS,
        "prompt_tokens_details": {"cached_tokens": cached},
    }});
    out.send(event(usage)).await?;
    out.send("data: [DONE]\n\n".into()).await?;
    out.stream.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    async fn read_request_rejects_non_json_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let mut s = TcpStream::connect(addr).await.unwrap();
            s.write_all(
                b"POST /v1/chat/completions HTTP/1.1\r\nContent-Length: 9\r\n\r\nnot-json!",
            )
            .await
            .unwrap();
        });
        let (mut stream, _) = listener.accept().await.unwrap();
        let err = read_request(&mut stream).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("body is not JSON"), "{err}");
        client.await.unwrap();
    }

    #[test]
    fn format_mock_title_maps_child_scripts_and_cleans_orchestrate_prompts() {
        for (input, expected) in [
            ("orch-scout ses_01a1ea3b", "Find parser bug"),
            ("orch-long-scout ses_01a1ea3b", "Find parser bug"),
            ("orch-fixer ses_01a1ea3b", "Fix off-by-one bug"),
            ("orch-long-fixer ses_01a1ea3b", "Fix off-by-one bug"),
            ("orch-tester ses_01a1ea3b", "Test parser fix"),
            ("orch-long-tester ses_01a1ea3b", "Test parser fix"),
            ("orch-docs ses_01a1ea3b", "Update changelog docs"),
            ("orch-long-docs ses_01a1ea3b", "Update changelog docs"),
            ("orch-review ses_01a1ea3b", "Review parser fix"),
            ("orch-long-review ses_01a1ea3b", "Review parser fix"),
            ("peer-child ses_01a1ea3b", "Check helper task"),
            ("orchestrate: fix the parser bug", "Fix the parser bug"),
            (
                "orchestrate-long: fix the parser bug with one worker per job",
                "Fix the parser bug with one",
            ),
            ("orchestrate", "orchestrate"),
            (
                "one two three four five six seven eight",
                "one two three four five six",
            ),
            ("hello world", "hello world"),
        ] {
            assert_eq!(format_mock_title(input), expected, "input: {input:?}");
        }
    }
}
