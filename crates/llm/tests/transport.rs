//! End-to-end transport tests against a minimal local HTTP server.

use ref_llm::{
    ApiKind, ChatMessage, Model, Provider, ProxySetting, Request, StreamEvent, UserContent,
};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

/// Serve one connection: read the request, write `head`, then each body
/// chunk with `delay` in between, then keep the socket open for `hold`.
async fn serve(
    head: String,
    chunks: Vec<String>,
    delay: Duration,
    hold: Duration,
) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 8192];
        // Read headers + body (Content-Length) of the request.
        loop {
            let n = sock.read(&mut buf).await.unwrap();
            req.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&req).to_string();
            if let Some(pos) = text.find("\r\n\r\n") {
                let len = text[..pos]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if req.len() >= pos + 4 + len {
                    break;
                }
            }
            if n == 0 {
                break;
            }
        }
        sock.write_all(head.as_bytes()).await.unwrap();
        for c in chunks {
            sock.write_all(format!("{:x}\r\n{c}\r\n", c.len()).as_bytes())
                .await
                .unwrap();
            sock.flush().await.unwrap();
            tokio::time::sleep(delay).await;
        }
        tokio::time::sleep(hold).await;
        sock.write_all(b"0\r\n\r\n").await.unwrap();
        String::from_utf8_lossy(&req).to_string()
    });
    (format!("http://{addr}/v1/"), task)
}

fn sse_head() -> String {
    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n".into()
}

fn provider(api: ApiKind, base_url: String, chunk_timeout: Duration) -> Provider {
    Provider {
        id: "test".into(),
        api,
        base_url,
        api_key: Some("sk-local".into()),
        headers: BTreeMap::new(),
        proxy: ProxySetting::Direct,
        set_cache_key: false,
        chunk_timeout,
    }
}

fn model() -> Model {
    Model {
        id: "m".into(),
        context: 0,
        output: 0,
        images: false,
        reasoning: false,
        options: Default::default(),
        temperature: None,
        top_p: None,
    }
}

fn request() -> Request {
    Request {
        system: vec!["sys".into()],
        messages: vec![ChatMessage::User(vec![UserContent::Text("hi".into())])],
        tools: vec![],
        session_id: "ses_1".into(),
    }
}

/// Stream one default request from `p` without cancellation.
async fn run_stream(
    p: &Provider,
    sink: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<ref_llm::Response, ref_llm::LlmError> {
    ref_llm::stream(p, &model(), &request(), &CancellationToken::new(), sink).await
}

#[tokio::test]
async fn chat_stream_end_to_end() {
    let chunks = vec![
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n".to_string(),
        "data: [DONE]\n\n".to_string(),
    ];
    let (url, server) = serve(sse_head(), chunks, Duration::from_millis(5), Duration::ZERO).await;
    let p = provider(ApiKind::OpenAIChat, url, Duration::from_secs(5));
    let mut events = Vec::new();
    let mut sink = |e: StreamEvent| events.push(e);
    let res = run_stream(&p, &mut sink).await.unwrap();
    assert_eq!(res.stop_reason, "stop");
    assert_eq!(res.usage.input, 10);
    assert!(matches!(&res.blocks[0], ref_llm::AssistantBlock::Text(t) if t == "Hello"));
    let req = server.await.unwrap();
    assert!(req.starts_with("POST /v1/chat/completions "));
    let lower = req.to_ascii_lowercase();
    assert!(lower.contains("authorization: bearer sk-local"));
    assert!(lower.contains("x-session-affinity: ses_1"));
    assert!(req.contains("\"stream\":true"));
}

#[tokio::test]
async fn http_error_is_classified() {
    let body = r#"{"error":{"message":"Rate limit reached","type":"rate_limit_error"}}"#;
    let head = format!(
        "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\nretry-after: 3\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let (url, _server) = serve(head, vec![], Duration::ZERO, Duration::ZERO).await;
    let p = provider(ApiKind::Anthropic, url, Duration::from_secs(5));
    let mut sink = |_e: StreamEvent| {};
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert_eq!(err.status, Some(429));
    assert!(err.retryable);
    assert_eq!(err.retry_after, Some(Duration::from_secs(3)));
    assert!(err.message.contains("Rate limit reached"));
}

#[tokio::test]
async fn idle_timeout_is_retryable() {
    let chunks = vec!["event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n".to_string()];
    let (url, _server) = serve(sse_head(), chunks, Duration::ZERO, Duration::from_secs(5)).await;
    let p = provider(ApiKind::Anthropic, url, Duration::from_millis(200));
    let mut sink = |_e: StreamEvent| {};
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable);
    assert!(err.message.contains("idle timeout"), "{}", err.message);
}

#[tokio::test]
async fn cancellation_aborts_stream() {
    let chunks = vec!["data: {\"type\":\"response.created\",\"response\":{}}\n\n".to_string()];
    let (url, _server) = serve(sse_head(), chunks, Duration::ZERO, Duration::from_secs(5)).await;
    let p = provider(ApiKind::OpenAIResponses, url, Duration::from_secs(30));
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        c2.cancel();
    });
    let mut sink = |_e: StreamEvent| {};
    let started = std::time::Instant::now();
    let err = ref_llm::stream(&p, &model(), &request(), &cancel, &mut sink)
        .await
        .unwrap_err();
    assert!(err.cancelled && !err.retryable);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn connection_refused_is_retryable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let p = provider(
        ApiKind::OpenAIChat,
        format!("http://{addr}/v1"),
        Duration::from_secs(5),
    );
    let mut sink = |_e: StreamEvent| {};
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable && !err.cancelled);
}

#[tokio::test]
async fn truncated_error_body_surfaces_read_error() {
    for head in [
        "HTTP/1.1 500 Internal Server Error\r\ncontent-type: text/plain\r\ncontent-length: 100\r\nconnection: close\r\n\r\npart",
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{\"error\":",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let head = head.to_string();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            sock.write_all(head.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
        });
        let p = provider(
            ApiKind::OpenAIChat,
            format!("http://{addr}/v1/"),
            Duration::from_secs(5),
        );
        let mut sink = |_e: StreamEvent| {};
        let err = run_stream(&p, &mut sink).await.unwrap_err();
        assert!(err.retryable, "{err:?}");
        assert!(err.message.contains("network error"), "{}", err.message);
    }
}

#[tokio::test]
async fn json_body_2xx_error_honors_body_and_header_retry_after() {
    // Header takes precedence over larger body_field and text while capturing all sources.
    let body = r#"{"error":{"message":"Rate limit reached. Please try again in 40s","type":"rate_limit_error","retry_after":17}}"#;
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nretry-after: 5\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let (url, _server) = serve(head, vec![], Duration::ZERO, Duration::ZERO).await;
    let p = provider(ApiKind::OpenAIChat, url, Duration::from_secs(5));
    let mut sink = |_e: StreamEvent| {};
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(err.retry_after, Some(Duration::from_secs(5)));
    assert_eq!(
        err.retry_hints,
        ref_llm::RetryHints {
            header: Some(Duration::from_secs(5)),
            body_field: Some(Duration::from_secs(17)),
            text: Some(Duration::from_secs(40)),
        }
    );

    // Without a header, body_field takes precedence over larger text.
    let body_only = r#"{"error":{"message":"Please try again in 30s","retry_after_ms":12500}}"#;
    let head_only = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body_only}",
        body_only.len()
    );
    let (url, _server) = serve(head_only, vec![], Duration::ZERO, Duration::ZERO).await;
    let p = provider(ApiKind::OpenAIChat, url, Duration::from_secs(5));
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(err.retry_after, Some(Duration::from_millis(12500)));
    assert_eq!(
        err.retry_hints,
        ref_llm::RetryHints {
            header: None,
            body_field: Some(Duration::from_millis(12500)),
            text: Some(Duration::from_secs(30)),
        }
    );
}

#[tokio::test]
async fn sse_error_events_honor_retry_after_across_apis() {
    let chat_chunks = vec![
        "data: {\"error\":{\"message\":\"Rate limited. Please try again in 7s\",\"code\":\"rate_limit_exceeded\"}}\n\n".to_string(),
    ];
    let (url, _server) = serve(sse_head(), chat_chunks, Duration::ZERO, Duration::ZERO).await;
    let p = provider(ApiKind::OpenAIChat, url, Duration::from_secs(5));
    let mut sink = |_e: StreamEvent| {};
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(err.retry_after, Some(Duration::from_secs(7)));

    let anthropic_chunks = vec![
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Overloaded\",\"retry_after\":9}}\n\n".to_string(),
    ];
    let (url, _server) = serve(sse_head(), anthropic_chunks, Duration::ZERO, Duration::ZERO).await;
    let p = provider(ApiKind::Anthropic, url, Duration::from_secs(5));
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(err.retry_after, Some(Duration::from_secs(9)));

    let responses_chunks = vec![
        "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"Please retry after 14 seconds\"}}}\n\n".to_string(),
    ];
    let (url, _server) = serve(sse_head(), responses_chunks, Duration::ZERO, Duration::ZERO).await;
    let p = provider(ApiKind::OpenAIResponses, url, Duration::from_secs(5));
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(err.retry_after, Some(Duration::from_secs(14)));
}

#[tokio::test]
async fn sse_response_failed_ignores_echoed_instructions_tools_and_output() {
    let responses_chunks = vec![format!(
        "data: {}\n\n",
        serde_json::json!({
            "type": "response.failed",
            "response": {
                "status": "failed",
                "instructions": "Please try again in 99s",
                "tools": [{"name": "t", "description": "retry after 88s"}],
                "output": [{"type": "message", "content": [{"type": "output_text", "text": "retry in 77s"}]}],
                "error": {
                    "code": "server_error",
                    "message": "Internal failure"
                }
            }
        })
    )];
    let (url, _server) = serve(sse_head(), responses_chunks, Duration::ZERO, Duration::ZERO).await;
    let p = provider(ApiKind::OpenAIResponses, url, Duration::from_secs(5));
    let mut sink = |_e: StreamEvent| {};
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(err.retry_after, None);

    let chat_chunks = vec![format!(
        "data: {}\n\n",
        serde_json::json!({
            "choices": [{"index": 0, "delta": {"content": "Please try again in 99s"}}],
            "error": {"code": "server_error", "message": "Internal failure"}
        })
    )];
    let (url, _server) = serve(sse_head(), chat_chunks, Duration::ZERO, Duration::ZERO).await;
    let p = provider(ApiKind::OpenAIChat, url, Duration::from_secs(5));
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(err.retry_after, None);
}

#[tokio::test]
async fn custom_http_proxy_routes_loopback_target() {
    let chunks = vec![
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"}}]}\n\n".to_string(),
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n".to_string(),
        "data: [DONE]\n\n".to_string(),
    ];
    let (proxy_url, proxy_server) =
        serve(sse_head(), chunks, Duration::from_millis(5), Duration::ZERO).await;
    let proxy_url = proxy_url.trim_end_matches("/v1/").to_string();

    let mut p = provider(
        ApiKind::OpenAIChat,
        "http://127.0.0.1:1/v1".into(),
        Duration::from_secs(5),
    );
    p.proxy = ProxySetting::Custom(proxy_url);

    let mut events = Vec::new();
    let mut sink = |e: StreamEvent| events.push(e);
    let res = run_stream(&p, &mut sink).await.unwrap();
    assert_eq!(res.stop_reason, "stop");
    assert!(matches!(&res.blocks[0], ref_llm::AssistantBlock::Text(t) if t == "Hello"));
    let req = proxy_server.await.unwrap();
    assert!(
        req.starts_with("POST http://127.0.0.1:1/v1/chat/completions "),
        "unexpected proxied request line: {req}"
    );
}

#[tokio::test]
async fn custom_socks5_and_socks5h_dns_behavior() {
    async fn start_mock_socks5() -> (u16, tokio::task::JoinHandle<(u8, Option<String>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            sock.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting[0], 0x05);
            let mut methods = vec![0u8; greeting[1] as usize];
            sock.read_exact(&mut methods).await.unwrap();
            sock.write_all(&[0x05, 0x00]).await.unwrap();

            let mut head = [0u8; 4];
            sock.read_exact(&mut head).await.unwrap();
            assert_eq!(head[0], 0x05);
            assert_eq!(head[1], 0x01); // CONNECT
            let atyp = head[3];
            let domain = match atyp {
                0x01 => {
                    let mut addr = [0u8; 4];
                    sock.read_exact(&mut addr).await.unwrap();
                    None
                }
                0x03 => {
                    let mut len = [0u8; 1];
                    sock.read_exact(&mut len).await.unwrap();
                    let mut host = vec![0u8; len[0] as usize];
                    sock.read_exact(&mut host).await.unwrap();
                    Some(String::from_utf8_lossy(&host).to_string())
                }
                0x04 => {
                    let mut addr = [0u8; 16];
                    sock.read_exact(&mut addr).await.unwrap();
                    None
                }
                other => panic!("unexpected SOCKS5 ATYP: {other:#x}"),
            };
            let mut dst_port = [0u8; 2];
            sock.read_exact(&mut dst_port).await.unwrap();
            // Reject CONNECT cleanly with connection refused (0x05) after capturing ATYP.
            let _ = sock
                .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            (atyp, domain)
        });
        (port, task)
    }

    // 1. socks5h:// delegates DNS resolution to the proxy (ATYP == 0x03).
    let (socks_port, socks_task) = start_mock_socks5().await;
    let mut p = provider(
        ApiKind::OpenAIChat,
        "http://proxy-dns-test.invalid/v1".into(),
        Duration::from_secs(5),
    );
    p.proxy = ProxySetting::Custom(format!("socks5h://127.0.0.1:{socks_port}"));
    let mut sink = |_e: StreamEvent| {};
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable, "{err:?}");
    let (atyp, domain) = socks_task.await.unwrap();
    assert_eq!(atyp, 0x03);
    assert_eq!(domain.as_deref(), Some("proxy-dns-test.invalid"));

    // 2. socks5:// resolves DNS locally and sends IPv4 (0x01) or IPv6 (0x04).
    let (socks_port, socks_task) = start_mock_socks5().await;
    let mut p = provider(
        ApiKind::OpenAIChat,
        "http://localhost:1/v1".into(),
        Duration::from_secs(5),
    );
    p.proxy = ProxySetting::Custom(format!("socks5://127.0.0.1:{socks_port}"));
    let err = run_stream(&p, &mut sink).await.unwrap_err();
    assert!(err.retryable, "{err:?}");
    let (atyp, domain) = socks_task.await.unwrap();
    assert!(
        atyp == 0x01 || atyp == 0x04,
        "expected IPv4 (0x01) or IPv6 (0x04) for socks5://, got {atyp:#x} ({domain:?})"
    );
}

#[tokio::test]
async fn invalid_proxy_returns_non_retryable_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let accepted_flag = accepted.clone();
    let server = tokio::spawn(async move {
        if listener.accept().await.is_ok() {
            accepted_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    });

    for bad_proxy in [
        ProxySetting::Invalid("unsupported proxy".into()),
        ProxySetting::Custom("ftp://127.0.0.1:1080".into()),
    ] {
        let mut p = provider(
            ApiKind::OpenAIChat,
            format!("http://{addr}/v1"),
            Duration::from_secs(5),
        );
        p.proxy = bad_proxy;
        let mut sink = |_e: StreamEvent| {};
        let err = run_stream(&p, &mut sink).await.unwrap_err();
        assert!(!err.retryable, "{err:?}");
        assert!(!err.cancelled, "{err:?}");
    }

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !accepted.load(std::sync::atomic::Ordering::SeqCst),
        "invalid proxy must never fall back to direct connection"
    );
    server.abort();
}
