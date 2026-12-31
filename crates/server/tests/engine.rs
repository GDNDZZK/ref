mod common;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use common::*;
use ref_llm::ApiKind::{self, Anthropic, OpenAIChat, OpenAIResponses};
use ref_proto::{
    ImageData, MessageSource, NotifyKind, Part, Request, Role, ServerFrame, SessionEvent,
    SessionStatus, ToolState,
};
use ref_server::hub::{Conn, Hub};
use ref_server::session::{PermReply, Session};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn markdown_preview_is_bound_to_finished_text() {
    use ref_server::api::handle;
    use sha2::{Digest, Sha256};

    let handler: Handler =
        Arc::new(|_, _| Reply::Text("![image](a.png) `[![](b)]` [link](c)".into()));
    let (_mock, hub, work, s) = run_turn(handler, "markdown-preview").await;
    image::DynamicImage::new_rgba8(2, 2)
        .save(work.join("a.png"))
        .unwrap();
    prompt(&hub, &s, "show image");
    wait_idle(&s).await;
    let msgs = messages(&s);
    let assistant = &msgs[1];
    let part = assistant
        .parts
        .iter()
        .position(|p| matches!(p, Part::Text { .. }))
        .unwrap();
    let conn = hello_conn(&hub);
    conn.lock().frontend = true;
    let request = |sid: &str, mid: &str, index: usize, src: &str| Request::GetImage {
        session_id: sid.into(),
        image_id: format!("{mid}:m{index}:{:x}", Sha256::digest(src.as_bytes())),
    };
    let preview = || request(&s.id, &assistant.id, part, "a.png");
    let unbound = async |req| {
        let err = handle(&hub, &conn, req).await.unwrap_err();
        assert_eq!(err.code, Some("preview_unbound"));
    };
    unbound(preview()).await;
    call(&hub, &conn, attach_request(&s, None)).await;
    let image = call(&hub, &conn, preview()).await;
    assert_eq!(image["image"]["mime"], "image/png");
    assert!(image["image"].get("id").is_none());
    assert_eq!(messages(&s).len(), msgs.len());
    for bad in ["b", "c", "not-in-message"] {
        unbound(request(&s.id, &assistant.id, part, bad)).await;
    }
    unbound(request(&s.id, &assistant.id, usize::MAX, "a.png")).await;
    unbound(request(&s.id, &msgs[0].id, part, "a.png")).await;
    let other = session(&hub, &work, "other", BUILD).await;
    call(&hub, &conn, attach_request(&other, None)).await;
    unbound(request(&other.id, &assistant.id, part, "a.png")).await;
    s.lock().messages[1].time_end = None;
    unbound(preview()).await;
    s.lock().messages[1] = assistant.clone();
    s.lock().messages[1].error = Some("aborted".into());
    unbound(preview()).await;
    {
        let mut st = s.lock();
        st.messages[1] = assistant.clone();
        st.always.insert("read".into());
        let ask = ref_config::PermissionRules::from_value(&json!({"read":"ask"})).0;
        Arc::make_mut(&mut st.cfg).permission = ask;
    }
    let denied = handle(&hub, &conn, preview()).await.unwrap_err();
    assert_eq!(denied.code, Some("preview_permission"));
    assert!(s.lock().perms.is_empty());
    Arc::make_mut(&mut s.lock().cfg).permission = Default::default();
    ref_server::ops::persist(&hub, &s);
    {
        let mut st = s.lock();
        st.messages.clear();
        st.window_start_seq = msgs.len() as u64;
    }
    assert!(call(&hub, &conn, preview()).await == image);
    s.lock().window_start_seq = 0;
    unbound(preview()).await;
    s.lock().messages = msgs.clone();
    call(&hub, &conn, undo_request(&s, None)).await;
    unbound(preview()).await;
}

#[tokio::test]
async fn basic_turn_and_persistence() {
    let (m, hub, _, s) =
        run_turn(Arc::new(|_, _| Reply::Text("Hello there".into())), "basic").await;
    prompt(&hub, &s, "hi");
    wait_idle(&s).await;
    assert_eq!(last_text(&s), "Hello there");
    let msgs = messages(&s);
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[1].usage.unwrap().input, MOCK_PROMPT_TOKENS);
    assert!(s.info().context.used > 0);
    // Tools sent with purpose first, in fixed order.
    let body = &m.bodies()[0];
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools[0]["function"]["name"], "read");
    let props = tools[0]["function"]["parameters"]["properties"]
        .as_object()
        .unwrap();
    assert_eq!(props.keys().next().unwrap(), "purpose");
    assert!(
        tools
            .iter()
            .any(|t| t["function"]["name"] == "create_session")
    );
    // Persisted to disk.
    let p = hub.store.load(&s.id).unwrap();
    assert_eq!(p.messages.len(), 2);
    // Title generated asynchronously.
    wait_session(&s, "title", |s| s.info().title == "Mock title").await;
}

#[tokio::test]
async fn tool_loop_errors_do_not_terminate_and_replay_is_stable() {
    let (m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![
                tool(
                    "c1",
                    "read",
                    json!({"purpose": "Read missing file", "path": "nope.txt"}),
                ),
                tool("c2", "no_such_tool", json!({"purpose": "x"})),
                ("c3".into(), "bash".into(), "{not json".into()),
                tool(
                    "c4",
                    "bash",
                    json!({"purpose": "Say hi", "command": "echo hi"}),
                ),
            ]),
            _ => Reply::Text("done".into()),
        }),
        "toolloop",
    )
    .await;
    prompt(&hub, &s, "go");
    wait_idle(&s).await;
    assert_eq!(last_text(&s), "done");
    let tools = tool_parts(&s);
    assert_eq!(tools.len(), 4);
    let states: Vec<ToolState> = tools
        .iter()
        .map(|p| {
            if let Part::Tool { state, .. } = p {
                *state
            } else {
                unreachable!()
            }
        })
        .collect();
    assert_eq!(
        states,
        [
            ToolState::Error,
            ToolState::Error,
            ToolState::Error,
            ToolState::Done
        ]
    );
    if let Part::Tool { purpose, input, .. } = &tools[0] {
        assert_eq!(purpose, "Read missing file");
        assert_eq!(input, &json!({"path": "nope.txt"}));
    }
    let bodies = m.bodies();
    assert_eq!(bodies.len(), 2);
    let results = tool_results(&bodies[1]);
    assert_eq!(results.len(), 4);
    assert!(
        results[1]["content"]
            .as_str()
            .unwrap()
            .contains("Unknown tool")
    );
    assert!(
        results[2]["content"]
            .as_str()
            .unwrap()
            .contains("Invalid JSON")
    );
    assert!(results[3]["content"].as_str().unwrap().contains("hi"));
    // Byte-identical replay: raw arguments incl. purpose.
    let am = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["role"] == "assistant")
        .unwrap()
        .clone();
    assert_eq!(
        am["tool_calls"][0]["function"]["arguments"],
        json!(json!({"purpose": "Read missing file", "path": "nope.txt"}).to_string())
    );
    // System prompt and tools identical between requests.
    assert_eq!(bodies[0]["messages"][0], bodies[1]["messages"][0]);
    assert_eq!(bodies[0]["tools"], bodies[1]["tools"]);
}

#[tokio::test]
async fn permission_ask_then_reply_and_deny() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![
            tool(
                "c1",
                "bash",
                json!({"purpose": "p1", "command": "echo one"}),
            ),
            tool(
                "c2",
                "bash",
                json!({"purpose": "p2", "command": "echo two"}),
            ),
            tool("c3", "delete", json!({"purpose": "p3", "path": "x"})),
        ]),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.permission = perms(json!({"bash": "ask", "delete": {"*": "deny", "keep": "allow"}}));
    let (hub, work) = hub(cfg, "perm");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "go");
    // First ask: allow once.
    wait_session(&s, "permission 1", |s| s.lock().perms.len() == 1).await;
    {
        let st = s.lock();
        assert_eq!(st.info.status, SessionStatus::WaitingPermission);
        assert_eq!(st.perms[0].request.input, json!({"command": "echo one"}));
        assert_eq!(st.perms[0].request.purpose, "p1");
    }
    let tx = s.lock().perms[0].tx.take().unwrap();
    tx.send(PermReply {
        allow: true,
        always: false,
    })
    .unwrap();
    // Second ask: deny.
    wait_session(&s, "permission 2", |s| {
        s.lock()
            .perms
            .first()
            .is_some_and(|p| p.request.call_id == "c2" && p.tx.is_some())
    })
    .await;
    let tx = s.lock().perms[0].tx.take().unwrap();
    tx.send(PermReply {
        allow: false,
        always: false,
    })
    .unwrap();
    wait_idle(&s).await;
    let tools = tool_parts(&s);
    let st: Vec<(ToolState, String)> = tools
        .iter()
        .map(|p| {
            if let Part::Tool { state, output, .. } = p {
                (*state, output.clone().unwrap_or_default())
            } else {
                unreachable!()
            }
        })
        .collect();
    assert_eq!(st[0].0, ToolState::Done);
    assert_eq!(
        st[1],
        (ToolState::Denied, "The user denied this tool call.".into())
    );
    assert_eq!(st[2].0, ToolState::Denied);
    assert!(st[2].1.contains("Permission denied by configuration"));
    assert_eq!(last_text(&s), "ok");
}

#[tokio::test]
async fn permission_always_allows_rest_of_session() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![
            tool("c1", "bash", json!({"purpose": "p", "command": "true"})),
            tool("c2", "bash", json!({"purpose": "p", "command": "true"})),
        ]),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.permission = perms(json!({"bash": "ask"}));
    let (hub, work) = hub(cfg, "always");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "go");
    wait_session(&s, "permission", |s| s.lock().perms.len() == 1).await;
    let tx = s.lock().perms[0].tx.take().unwrap();
    tx.send(PermReply {
        allow: true,
        always: true,
    })
    .unwrap();
    wait_idle(&s).await;
    assert!(tool_parts(&s).iter().all(|p| matches!(
        p,
        Part::Tool {
            state: ToolState::Done,
            ..
        }
    )));
}

/// Agent-specific delay (seconds) for the bash tool.
const DELAY: f64 = 0.4;

#[tokio::test]
async fn agent_permission_overrides_global_and_delay_applies() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "c1",
            "bash",
            json!({"purpose": "p", "command": "echo delayed"}),
        )]),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.permission = perms(json!({"bash": "deny"}));
    cfg.agents.get_mut(BUILD).unwrap().permission = perms(json!({"bash": "allow"}));
    cfg.delay = vec![("bash".into(), 5.0)];
    cfg.agents.get_mut(BUILD).unwrap().delay = vec![("bash".into(), DELAY)];
    let (hub, work) = hub(cfg, "delay");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let start = std::time::Instant::now();
    prompt(&hub, &s, "go");
    wait_session(&s, "delayed state", |s| {
        tool_parts(s).iter().any(|p| {
            matches!(
                p,
                Part::Tool {
                    state: ToolState::Delayed,
                    run_at: Some(_),
                    ..
                }
            )
        })
    })
    .await;
    wait_idle(&s).await;
    let el = start.elapsed();
    assert!(
        el >= Duration::from_secs_f64(DELAY) && el < Duration::from_secs(4),
        "{el:?}"
    );
    assert!(matches!(
        &tool_parts(&s)[0],
        Part::Tool {
            state: ToolState::Done,
            ..
        }
    ));
}

#[tokio::test]
async fn an_allowed_tool_no_longer_shows_waiting_for_permission_during_its_delay() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "c1",
            "bash",
            json!({"purpose": "p", "command": "echo hi"}),
        )]),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.permission = perms(json!({"bash": "ask"}));
    cfg.delay = vec![("bash".into(), 1.5)];
    let (hub, work) = hub(cfg, "ask-delay");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "go");
    wait_session(&s, "waiting", |s| {
        s.info().status == SessionStatus::WaitingPermission
    })
    .await;
    let call_id = s.lock().perms[0].request.call_id.clone();
    let conn = hub.add_conn();
    let reply = Request::PermissionReply {
        session_id: s.id.clone(),
        call_id,
        allow: true,
        always: false,
    };
    call(&hub, &conn, reply).await;

    // The countdown runs, and the session is no longer waiting for the user.
    wait_tool_state(&s, ToolState::Delayed).await;
    assert_ne!(s.info().status, SessionStatus::WaitingPermission);
    assert!(
        hub.infos()
            .iter()
            .all(|i| i.status != SessionStatus::WaitingPermission)
    );
    wait_idle(&s).await;
}

#[tokio::test]
async fn abort_during_delay_and_stream() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "c1",
            "bash",
            json!({"purpose": "p", "command": "echo x"}),
        )]),
        1 => Reply::Hang("partial".into()),
        _ => Reply::Text("after".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.delay = vec![("bash".into(), 30.0)];
    let (hub, work) = hub(cfg, "abort");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "go");
    wait_tool_state(&s, ToolState::Delayed).await;
    ref_server::engine::abort(&hub, &s, true);
    wait_idle(&s).await;
    let tools = tool_parts(&s);
    assert!(
        matches!(&tools[0], Part::Tool { state: ToolState::Cancelled, output: Some(o), .. } if o == "Cancelled by user.")
    );
    let last = messages(&s).last().unwrap().clone();
    assert_eq!(last.error.as_deref(), Some("Aborted"));
    assert_eq!(s.info().status, SessionStatus::Idle);

    // Next prompt: the cancelled tool still has a result; then abort mid-stream.
    prompt(&hub, &s, "again");
    wait_session(&s, "partial text", |s| last_text(s) == "partial").await;
    ref_server::engine::abort(&hub, &s, true);
    wait_idle(&s).await;
    let bodies = m.bodies();
    assert_eq!(tool_results(&bodies[1]).len(), 1);
    let last = messages(&s).last().unwrap().clone();
    assert_eq!(last.role, Role::Assistant);
    assert_eq!(last.error.as_deref(), Some("Aborted"));
    assert_eq!(last.raw_text(), "partial");
}

#[tokio::test]
async fn retry_on_500_then_success() {
    let (m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 | 1 => Reply::Status(500, r#"{"error":{"message":"internal"}}"#.into()),
            _ => Reply::Text("recovered".into()),
        }),
        "retry",
    )
    .await;
    prompt(&hub, &s, "go");
    wait_idle(&s).await;
    assert_eq!(last_text(&s), "recovered");
    assert_eq!(m.count(), 3);
    // Failed partial messages are removed: only user + final assistant.
    assert_eq!(messages(&s).len(), 2);
}

#[tokio::test]
async fn retry_limit_stops_after_three_attempts() {
    let m = mock(Arc::new(|_, _| {
        Reply::Status(400, r#"{"error":{"message":"bad request"}}"#.into())
    }))
    .await;
    let (hub, work) = hub_with(config(&m.url), "fail", |opts| opts.retry_limit = Some(3));
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "go");
    wait_idle(&s).await;
    assert_eq!(m.count(), 3);
    let last = messages(&s).last().unwrap().clone();
    assert!(last.error.unwrap().contains("bad request"));
}

#[tokio::test]
async fn quota_400_and_401_retry_past_three_attempts_without_limit() {
    let cases = [
        (
            "429-quota",
            Reply::StatusWithHeaders(
                429,
                vec![("retry-after".into(), "0.02".into())],
                r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#.into(),
            ),
        ),
        (
            "400-bad",
            Reply::Status(400, r#"{"error":{"message":"bad request"}}"#.into()),
        ),
        (
            "401-auth",
            Reply::Status(401, r#"{"error":{"message":"invalid api key"}}"#.into()),
        ),
    ];
    for (tag, err_reply) in cases {
        let m = mock(Arc::new(move |n, _| {
            if n < 4 {
                err_reply.clone()
            } else {
                Reply::Text(format!("recovered-{tag}"))
            }
        }))
        .await;
        let (hub, work) = hub(config(&m.url), tag);
        assert_eq!(hub.opts.retry_limit, None);
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        prompt(&hub, &s, "go");
        wait_idle(&s).await;
        assert_eq!(last_text(&s), format!("recovered-{tag}"), "{tag}");
        assert_eq!(m.count(), 5, "{tag}");
        assert!(s.info().last_error.is_none(), "{tag}");
        assert_eq!(messages(&s).len(), 2, "{tag}");
    }
}

#[test]
fn backoff_math() {
    use ref_server::engine::backoff;
    let b = Duration::from_secs(2);
    let max = Duration::from_secs(600);
    assert_eq!(backoff(b, 1, max, None, 0.0), Duration::from_secs(2));
    assert_eq!(backoff(b, 3, max, None, 0.0), Duration::from_secs(8));
    assert_eq!(backoff(b, 20, max, None, 0.0), max);
    assert_eq!(backoff(b, 20, max, None, 0.2), max);
    assert_eq!(
        backoff(b, 1, max, Some(Duration::from_secs(30)), 0.0),
        Duration::from_secs(30)
    );
    assert_eq!(
        backoff(b, 1, max, Some(Duration::from_secs(9999)), 0.0),
        max
    );
    let j = backoff(b, 2, max, None, -0.2);
    assert!((j.as_secs_f64() - 3.2).abs() < 1e-9);
}

fn non_system(body: &serde_json::Value) -> Vec<serde_json::Value> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["role"] != "system")
        .cloned()
        .collect()
}

#[tokio::test]
async fn compact_context_tool_keeps_history_but_sends_summary_only() {
    let (m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "compact_context",
                json!({"purpose": "p", "summary": "The user wants X. Done Y."}),
            )]),
            _ => Reply::Text("continuing".into()),
        }),
        "compact",
    )
    .await;
    prompt(&hub, &s, "start");
    wait_idle(&s).await;
    let msgs = messages(&s);
    // History retained: [start, assistant(tool), summary, continuing].
    assert_eq!(msgs.len(), 4, "{msgs:#?}");
    assert_eq!(msgs[0].raw_text(), "start");
    assert_eq!(msgs[2].source, MessageSource::Compaction);
    assert!(msgs[2].raw_text().contains("The user wants X. Done Y."));
    assert_eq!(last_text(&s), "continuing");
    let bodies = m.bodies();
    let second = non_system(&bodies[1]);
    assert_eq!(second.len(), 1, "{second:#?}");
    assert!(
        second[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("[Context compacted.")
    );
    // The next request extends the same effective prefix (prompt caching).
    prompt(&hub, &s, "more");
    wait_idle(&s).await;
    let third = non_system(&m.bodies()[2]);
    // [summary, continuing, more]
    assert_eq!(third.len(), 3, "{third:#?}");
    assert_eq!(third[0], second[0]);
    assert!(third.iter().all(|x| x["content"] != "start"));
    // Persisted with the full transcript.
    assert_eq!(hub.store.load(&s.id).unwrap().messages.len(), 6);
}

#[tokio::test]
async fn compact_context_injects_current_todos_with_staleness_note() {
    let (m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "todo",
                json!({
                    "purpose": "Track steps",
                    "todos": [
                        {"content": "Read code", "status": "completed"},
                        {"content": "Fix bug", "status": "in_progress"}
                    ]
                }),
            )]),
            1 => Reply::Tools(vec![tool(
                "c2",
                "compact_context",
                json!({"purpose": "Compact context", "summary": "Read code; fixing bug."}),
            )]),
            _ => Reply::Text("continuing".into()),
        }),
        "compact_todos",
    )
    .await;
    prompt(&hub, &s, "start");
    wait_idle(&s).await;
    assert_eq!(last_text(&s), "continuing");

    let bodies = m.bodies();
    let compacted_req = non_system(&bodies[2]);
    assert_eq!(compacted_req.len(), 1, "{compacted_req:#?}");
    let text = compacted_req[0]["content"].as_str().unwrap();
    assert!(text.contains("Read code; fixing bug."), "{text}");
    assert!(
        text.contains(
            "[Todo list at compaction time (may be stale or inaccurate; prefer the summary above):]\n\n- [x] Read code\n- [~] Fix bug"
        ),
        "{text}"
    );
    assert!(text.ends_with("[Continue from here.]"), "{text}");
}

#[tokio::test]
async fn manual_compaction_uses_model_summary_and_undo_restores_context() {
    let (m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Text("first answer".into()),
            1 => Reply::Text("## Goal\n- summary text".into()),
            _ => Reply::Text("later".into()),
        }),
        "manualcompact",
    )
    .await;
    prompt(&hub, &s, "q");
    wait_idle(&s).await;
    ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual).unwrap();
    wait_idle(&s).await;
    let msgs = messages(&s);
    assert_eq!(msgs.len(), 3, "{msgs:#?}");
    assert_eq!(msgs[0].raw_text(), "q");
    assert_eq!(msgs[2].source, MessageSource::Compaction);
    assert!(msgs[2].raw_text().contains("summary text"));
    let b = m.bodies();
    assert!(b[1].get("tools").is_none());
    // Default compaction prompt (no compaction agent configured) as the system prompt.
    assert_eq!(
        b[1]["messages"][0]["content"],
        ref_config::COMPACTION_PROMPT
    );
    // Context usage estimated from the new effective context (system + tools + summary),
    // not the last reported usage.
    let used = s.info().context.used;
    assert!(
        used > 0 && used != MOCK_PROMPT_TOKENS + MOCK_COMPLETION_TOKENS,
        "{used}"
    );
    // Compacting again without new assistant output is refused.
    ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual).unwrap();
    wait_idle(&s).await;
    assert_eq!(m.count(), 2);

    prompt(&hub, &s, "next");
    wait_idle(&s).await;
    let after = non_system(&m.bodies()[2]);
    assert_eq!(after.len(), 1, "{after:#?}");
    let c = after[0]["content"].as_str().unwrap();
    assert!(
        c.contains("summary text") && c.ends_with("next") && !c.contains("first answer"),
        "{c}"
    );

    // Undo from the compaction message: the old context becomes effective again.
    let conn = hello_conn(&hub);
    let cid = msgs[2].id.clone();
    call(&hub, &conn, undo_request(&s, Some(cid))).await;
    assert_eq!(messages(&s).len(), 2);
    prompt(&hub, &s, "again");
    wait_idle(&s).await;
    let restored = non_system(&m.bodies()[3]);
    assert_eq!(restored.len(), 3);
    assert_eq!(restored[0]["content"], "q");
}

#[tokio::test]
async fn compaction_agent_prompt_and_model_from_config() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Text("first answer".into()),
        _ => Reply::Text("custom summary".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.providers.get_mut("mock").unwrap().models.insert(
        "small".into(),
        ref_config::ModelConfig {
            key: "small".into(),
            id: "small-wire".into(),
            name: "Small".into(),
            context: 10_000,
            ..Default::default()
        },
    );
    cfg.agents.insert(
        "compaction".into(),
        ref_config::AgentConfig {
            name: "compaction".into(),
            prompt: "CUSTOM COMPACTION PROMPT".into(),
            model: Some(ref_proto::ModelRef {
                provider: "mock".into(),
                model: "small".into(),
                variant: None,
            }),
            hidden: true,
            ..Default::default()
        },
    );
    let (hub, work) = hub(cfg, "compactagent");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "q");
    wait_idle(&s).await;
    ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual).unwrap();
    wait_idle(&s).await;
    let b = m.bodies();
    assert_eq!(b[0]["model"], "m");
    assert_eq!(b[1]["model"], "small-wire");
    assert_eq!(b[1]["messages"][0]["content"], "CUSTOM COMPACTION PROMPT");
    let tail = non_system(&b[1]);
    assert_eq!(tail.len(), 3);
    assert_eq!(tail[2]["content"], ref_server::compaction::SUMMARY_REQUEST);
    assert!(messages(&s)[2].raw_text().contains("custom summary"));
    // Hidden agents are not offered to frontends and cannot run sessions.
    let conn = hello_conn(&hub);
    let r = call(&hub, &conn, ref_proto::Request::GetConfig { cwd: None }).await;
    let names: Vec<&str> = r["config"]["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"compaction"), "{names:?}");
    let e = ref_server::api::handle(
        &hub,
        &conn,
        ref_proto::Request::SetAgent {
            session_id: s.id.clone(),
            agent: "compaction".into(),
        },
    )
    .await;
    assert!(e.is_err());
}

#[tokio::test]
async fn recommend_compaction_notice_once_per_epoch() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "c1",
            "bash",
            json!({"purpose": "p", "command": "echo hi"}),
        )]),
        1 => Reply::Text("done".into()),
        2 => Reply::Text("second".into()),
        3 => Reply::Tools(vec![tool(
            "c2",
            "compact_context",
            json!({"purpose": "p", "summary": "S"}),
        )]),
        _ => Reply::Text("fresh".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.compaction.recommend = 1000.0;
    let (hub, work) = hub(cfg, "notice");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "go");
    wait_idle(&s).await;
    // Injected after the tool batch, before the next request of the same run.
    let msgs = messages(&s);
    assert_eq!(msgs.len(), 4, "{msgs:#?}");
    assert_eq!(msgs[2].source, MessageSource::Reminder);
    let text = msgs[2].raw_text();
    let expected = format!(
        "[Context notice] This conversation has used {} of {MOCK_CONTEXT} tokens (10%), past the recommended compaction point (1000 tokens).",
        MOCK_PROMPT_TOKENS + MOCK_COMPLETION_TOKENS
    );
    assert!(text.starts_with(&expected), "{text}");
    let b1 = non_system(&m.bodies()[1]);
    assert_eq!(b1[b1.len() - 2]["role"], "tool");
    assert_eq!(b1[b1.len() - 1]["role"], "user");
    assert!(
        b1[b1.len() - 1]["content"]
            .as_str()
            .unwrap()
            .starts_with("[Context notice]")
    );
    assert!(s.lock().context_notice);
    assert!(
        hub.store.load(&s.id).unwrap().context_notice,
        "flag persisted"
    );
    // Only once per context epoch.
    prompt(&hub, &s, "two");
    wait_idle(&s).await;
    let count = |s: &Arc<ref_server::session::Session>| {
        messages(s)
            .iter()
            .filter(|m| m.source == MessageSource::Reminder)
            .count()
    };
    assert_eq!(count(&s), 1);
    // After a compaction it can fire again; with no further request in the run it is
    // appended at the end (and goes out with the next prompt).
    prompt(&hub, &s, "three");
    wait_idle(&s).await;
    assert_eq!(count(&s), 2);
    let last = messages(&s).last().unwrap().clone();
    assert_eq!(last.source, MessageSource::Reminder);
    assert_eq!(s.info().status, SessionStatus::Idle);
    assert_eq!(m.count(), 5, "no extra run for the notice");
}

#[tokio::test]
async fn recommend_compaction_notice_mentions_todo_only_when_enabled() {
    let cases = [(true, "enabled"), (false, "disabled")];
    for (has_todo, tag) in cases {
        let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
        let mut cfg = config(&m.url);
        cfg.compaction.recommend = 1000.0;
        if !has_todo {
            cfg.permission = perms(json!({"todo": "deny"}));
        }
        let (hub, work) = hub(cfg, &format!("notice-todo-{tag}"));
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        prompt(&hub, &s, "go");
        wait_idle(&s).await;
        let notice = messages(&s)
            .into_iter()
            .find(|m| m.source == MessageSource::Reminder)
            .expect("expected context notice reminder");
        let text = notice.raw_text();
        assert!(text.starts_with("[Context notice]"), "{tag}: {text}");
        assert!(text.contains("compact_context"), "{tag}: {text}");
        if has_todo {
            assert!(
                text.contains("update the todo list first if needed, then call compact_context"),
                "{tag}: {text}"
            );
        } else {
            assert!(!text.contains("todo"), "{tag}: {text}");
        }
    }
}

#[tokio::test]
async fn mcp_status_request() {
    let m = mock(Arc::new(|_, _| Reply::Text("x".into()))).await;
    let mut cfg = config(&m.url);
    cfg.mcp.insert(
        "off".into(),
        ref_config::McpConfig::Local {
            command: vec!["true".into()],
            environment: Default::default(),
            cwd: None,
            enabled: false,
            timeout_ms: None,
        },
    );
    let (hub, _work) = hub(cfg, "mcpstatus");
    let conn = hello_conn(&hub);
    let r = call(
        &hub,
        &conn,
        ref_proto::Request::McpStatus {
            cwd: Some("/".into()),
        },
    )
    .await;
    assert_eq!(
        r["servers"],
        json!([{"name": "off", "status": ref_proto::MCP_DISABLED, "error": null, "tools": []}])
    );
    let r = call(&hub, &conn, ref_proto::Request::GetConfig { cwd: None }).await;
    assert_eq!(
        r["config"]["mcp"],
        json!([["off", ref_proto::MCP_DISABLED]])
    );
}

#[tokio::test]
async fn context_window_tool() {
    let (_m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Text("a".into()),
            1 => Reply::Tools(vec![tool("c1", "context_window", json!({"purpose": "p"}))]),
            _ => Reply::Text("b".into()),
        }),
        "ctx",
    )
    .await;
    prompt(&hub, &s, "1");
    wait_idle(&s).await;
    prompt(&hub, &s, "2");
    wait_idle(&s).await;
    let out = match &tool_parts(&s)[0] {
        Part::Tool {
            output: Some(o), ..
        } => o.clone(),
        _ => panic!(),
    };
    let expected = format!(
        "Context window for \"main\": used {} tokens of {MOCK_CONTEXT} (10%)",
        MOCK_PROMPT_TOKENS + MOCK_COMPLETION_TOKENS
    );
    assert!(out.contains(&expected), "{out}");
    assert!(out.contains("Recommended compaction at 6000"), "{out}");
}

#[tokio::test]
async fn peer_send_message_between_sessions() {
    let m = mock(Arc::new(|_, body| {
        let all = body.to_string();
        let last_user = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|x| x["role"] == "user")
            .cloned()
            .unwrap();
        let lu = last_user["content"].to_string();
        if lu.contains("ping bob") && !all.contains("\"role\":\"tool\"") {
            Reply::Tools(vec![tool(
                "c1",
                "send_message",
                json!({"purpose": "p", "to": "ボブ", "message": "hello bob"}),
            )])
        } else if lu.contains("[Message from session") {
            Reply::Text("bob got it".into())
        } else {
            Reply::Text("ok".into())
        }
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "peers");
    let alice = session(&hub, &work, "alice", BUILD).await;
    let bob = session(&hub, &work, "ボブ", BUILD).await;
    prompt(&hub, &alice, "ping bob");
    wait_idle(&alice).await;
    wait_session(&bob, "bob replied", |s| last_text(s) == "bob got it").await;
    wait_idle(&bob).await;
    let bm = messages(&bob);
    assert!(matches!(&bm[0].source, MessageSource::Peer { from_name, .. } if from_name == "alice"));
    assert!(bm[0].raw_text().contains("hello bob"));
    assert!(bm[0].raw_text().contains(&format!("(id {})", alice.id)));
    let (out, meta) = match &tool_parts(&alice)[0] {
        Part::Tool {
            output: Some(o),
            meta,
            ..
        } => (o.clone(), meta.clone()),
        _ => panic!(),
    };
    assert!(out.starts_with("Delivered to \"ボブ\""), "{out}");
    // message_status: read.
    let msg_id = out
        .split("Message id ")
        .nth(1)
        .unwrap()
        .split('.')
        .next()
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(
        meta,
        Some(json!({"session_id": bob.id, "message_id": msg_id}))
    );
    let st = ref_server::peers::run(
        &hub,
        &alice,
        "message_status",
        &json!({"message_id": msg_id}),
    )
    .await;
    assert!(st.text.contains("read"), "{}", st.text);
    assert_eq!(
        st.meta,
        Some(json!({"session_id": bob.id, "message_id": msg_id}))
    );
    // list_sessions + read_session.
    let ls = ref_server::peers::run(&hub, &alice, "list_sessions", &json!({})).await;
    assert!(ls.text.starts_with("2 live session(s):"));
    assert!(ls.text.contains("\"alice\" (id") && ls.text.contains("(you)"));
    assert!(ls.meta.is_none());
    let rs = ref_server::peers::run(
        &hub,
        &alice,
        "read_session",
        &json!({"session": "ボブ", "page_size": 1}),
    )
    .await;
    assert!(
        rs.text
            .contains("messages 2–2 of 2 (page 1/2, newest first)"),
        "{}",
        rs.text
    );
    assert!(rs.text.contains("bob got it"));
    assert_eq!(rs.meta, Some(json!({"session_id": bob.id})));
    // Self target and unknown target errors.
    let e = ref_server::peers::run(
        &hub,
        &alice,
        "send_message",
        &json!({"to": "alice", "message": "x"}),
    )
    .await;
    assert!(e.is_error);
    let e = ref_server::peers::run(
        &hub,
        &alice,
        "send_message",
        &json!({"to": "carol", "message": "x"}),
    )
    .await;
    assert!(e.is_error && e.text.contains("no live session named"));
    // Case-insensitive resolution.
    assert_eq!(
        ref_server::peers::resolve(&hub, "ALICE", None).unwrap().id,
        alice.id
    );

    // User slash commands (no LLM turn).
    let cmd = |s, c: &str, a: &str| ref_server::peers::user_command(&hub, s, c, a);
    let p = cmd(&alice, "peers", "").unwrap();
    assert!(
        p.starts_with("You are \"alice\"")
            && p.contains("Other live sessions (1)")
            && p.contains("ボブ"),
        "{p}"
    );
    let outbox = cmd(&alice, "peers-outbox", "").unwrap();
    assert!(
        outbox.contains("to \"ボブ\"") && outbox.contains("read") && outbox.contains("hello bob"),
        "{outbox}"
    );
    let inbox = cmd(&bob, "peers-inbox", "").unwrap();
    assert!(
        inbox.contains("1 received")
            && inbox.contains("from \"alice\"")
            && inbox.contains("hello bob"),
        "{inbox}"
    );
    assert!(!inbox.contains("[Message from session"), "{inbox}");
    assert!(
        cmd(&alice, "peers-inbox", "")
            .unwrap()
            .starts_with("Inbox is empty")
    );
    assert_eq!(
        cmd(&alice, "peers-name", "").unwrap(),
        "Current name: \"alice\""
    );
    assert!(
        cmd(&alice, "peers-name", "ボブ").is_err(),
        "duplicate name must be rejected"
    );
    assert_eq!(
        cmd(&alice, "peers-name", "爱丽丝 🌸").unwrap(),
        "Renamed to \"爱丽丝 🌸\"."
    );
    assert_eq!(alice.lock().info.name, "爱丽丝 🌸");
    assert!(cmd(&alice, "nope", "").is_err());
}

#[tokio::test]
async fn queued_message_delivered_after_current_step() {
    let (m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "bash",
                json!({"purpose": "p", "command": "sleep 0.5"}),
            )]),
            _ => Reply::Text("ok".into()),
        }),
        "queue",
    )
    .await;
    prompt(&hub, &s, "first");
    wait_tool_state(&s, ToolState::Running).await;
    prompt(&hub, &s, "second while busy");
    assert_eq!(s.lock().queue.len(), 1);
    wait_idle(&s).await;
    assert_eq!(m.count(), 2);
    let body = m.bodies()[1].to_string();
    assert!(body.contains("second while busy"));
    // Queued message appended after the tool results.
    let msgs = messages(&s);
    assert_eq!(msgs[2].raw_text(), "second while busy");
}

#[tokio::test]
async fn remove_queued_message_before_delivery() {
    let (m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "bash",
                json!({"purpose": "p", "command": "sleep 0.5"}),
            )]),
            _ => Reply::Text("ok".into()),
        }),
        "unqueue",
    )
    .await;
    let conn = hello_conn(&hub);
    let req = |text: &str| ref_proto::Request::Prompt {
        session_id: s.id.clone(),
        text: text.into(),
        images: vec![],
    };
    let r = call(&hub, &conn, req("first")).await;
    assert_eq!(r["queued"], false);
    assert!(r["message_id"].as_str().is_some_and(|id| !id.is_empty()));
    wait_tool_state(&s, ToolState::Running).await;
    let r = call(&hub, &conn, req("withdrawn while busy")).await;
    assert_eq!(r["queued"], true);
    let id = r["message_id"].as_str().unwrap().to_string();
    assert_eq!(
        s.lock().queue.front().map(|m| m.id.clone()),
        Some(id.clone())
    );
    assert!(
        hub.store
            .load(&s.id)
            .unwrap()
            .messages
            .iter()
            .any(|m| m.id == id),
        "queued prompt saved"
    );
    // Attach snapshots list it (frontends rebuild their queued rows from this).
    let attach = ref_proto::Request::Attach {
        session_id: s.id.clone(),
        foreground: false,
        limit: None,
        goal: None,
    };
    let snap = call(&hub, &conn, attach.clone()).await;
    assert_eq!(snap["snapshot"]["queued"][0]["id"], id.as_str());
    let remove = |id: &str| ref_proto::Request::RemoveQueued {
        session_id: s.id.clone(),
        message_id: id.into(),
    };
    let r = call(&hub, &conn, remove(&id)).await;
    assert_eq!(r["removed"], true);
    assert_eq!(r["text"], "withdrawn while busy");
    assert!(r["images"] == json!([]));
    assert!(s.lock().queue.is_empty());
    let snap = call(&hub, &conn, attach).await;
    assert_eq!(snap["snapshot"]["queued"], json!([]));
    // Not persisted either (saves include the queue).
    assert!(!s.persisted().messages.iter().any(|m| m.id == id));
    assert!(
        !hub.store
            .load(&s.id)
            .unwrap()
            .messages
            .iter()
            .any(|m| m.id == id)
    );
    // Removing again: nothing left to remove.
    let r = call(&hub, &conn, remove(&id)).await;
    assert_eq!(r["removed"], false);
    wait_idle(&s).await;
    // The run finishes its tool step and never sends the withdrawn prompt.
    assert_eq!(m.count(), 2);
    assert!(
        !m.bodies()
            .iter()
            .any(|b| b.to_string().contains("withdrawn while busy"))
    );
    assert!(
        !messages(&s)
            .iter()
            .any(|m| m.id == id || m.raw_text().contains("withdrawn"))
    );
    assert!(
        !hub.store
            .load(&s.id)
            .unwrap()
            .messages
            .iter()
            .any(|m| m.id == id)
    );
}

#[tokio::test]
async fn remove_queued_after_delivery_removes_nothing() {
    let (m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "bash",
                json!({"purpose": "p", "command": "sleep 0.3"}),
            )]),
            _ => Reply::Text("ok".into()),
        }),
        "unqueue-late",
    )
    .await;
    let conn = hello_conn(&hub);
    prompt(&hub, &s, "first");
    wait_tool_state(&s, ToolState::Running).await;
    let r = call(
        &hub,
        &conn,
        ref_proto::Request::Prompt {
            session_id: s.id.clone(),
            text: "second".into(),
            images: vec![],
        },
    )
    .await;
    assert_eq!(r["queued"], true);
    let id = r["message_id"].as_str().unwrap().to_string();
    wait_idle(&s).await;
    // Delivered at the safe point after the tool step.
    assert!(messages(&s).iter().any(|m| m.id == id));
    let r = call(
        &hub,
        &conn,
        ref_proto::Request::RemoveQueued {
            session_id: s.id.clone(),
            message_id: id.clone(),
        },
    )
    .await;
    assert_eq!(r["removed"], false);
    // The delivered message stays in the conversation.
    assert_eq!(messages(&s).iter().filter(|m| m.id == id).count(), 1);
    assert!(m.bodies()[1].to_string().contains("second"));
    // Unknown session: error.
    let e = ref_server::api::handle(
        &hub,
        &conn,
        ref_proto::Request::RemoveQueued {
            session_id: "nope".into(),
            message_id: id,
        },
    )
    .await;
    assert!(e.is_err());
}

#[tokio::test]
async fn busy_since_is_the_run_start_and_cleared_when_idle() {
    let (_m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "c1",
                "bash",
                json!({"purpose": "p", "command": "sleep 0.3"}),
            )]),
            _ => Reply::Text("ok".into()),
        }),
        "busy-since",
    )
    .await;
    assert_eq!(s.info().busy_since, None);
    let before = ref_proto::now_ms();
    prompt(&hub, &s, "first");
    let started = s.info().busy_since.expect("set when the run starts");
    assert!(started >= before && started <= ref_proto::now_ms());
    wait_session(&s, "running", |s| s.info().status == SessionStatus::Running).await;
    // Kept across status changes within the run; visible in the live list; never persisted.
    assert_eq!(s.info().busy_since, Some(started));
    assert!(
        hub.infos()
            .iter()
            .any(|i| i.id == s.id && i.busy_since == Some(started))
    );
    assert_eq!(s.persisted().info.busy_since, None);
    wait_idle(&s).await;
    assert_eq!(s.info().busy_since, None);
}

#[tokio::test]
async fn manual_compaction_never_shows_busy_since_while_idle() {
    let (_m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Text("answer".into()),
            _ => Reply::Text("## Goal\n- summary".into()),
        }),
        "compact-busy",
    )
    .await;
    prompt(&hub, &s, "q");
    wait_idle(&s).await;
    let conn = hello_conn(&hub);
    conn.lock().fg.insert(s.id.clone());
    conn.out.drain();

    ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual).unwrap();
    assert_eq!(s.info().status, SessionStatus::Busy);
    assert!(s.info().busy_since.is_some());
    wait_idle(&s).await;
    assert_eq!(s.info().status, SessionStatus::Idle);
    assert_eq!(s.info().busy_since, None);

    let infos: Vec<_> = conn
        .out
        .drain()
        .into_iter()
        .filter_map(|f| match f {
            ref_proto::ServerFrame::Event {
                event: SessionEvent::Info { info },
                ..
            } => Some(info),
            _ => None,
        })
        .collect();
    assert!(infos.iter().any(|i| i.status == SessionStatus::Compacting));
    for i in &infos {
        assert_eq!(
            i.busy_since.is_some(),
            !i.status.is_idle(),
            "status {:?} with busy_since {:?}",
            std::mem::discriminant(&i.status),
            i.busy_since
        );
    }
}

#[tokio::test]
async fn create_session_must_report_and_close_rules() {
    let m = mock(Arc::new(|_, body| {
        let msgs = body["messages"].as_array().unwrap();
        let sys = msgs[0]["content"].as_str().unwrap_or("");
        let last_user = msgs.iter().rev().find(|x| x["role"] == "user").map(|x| x["content"].to_string()).unwrap_or_default();
        let has_tools = body["tools"].as_array().is_some_and(|t| t.iter().any(|t| t["function"]["name"] == "create_session"));
        if has_tools && last_user.contains("spawn a worker") && !body.to_string().contains("\"role\":\"tool\"") {
            assert!(sys.contains("Agents available for create_session:\n- build: Builder\n- worker: Worker"));
            return Reply::Tools(vec![tool(
                "c1",
                "create_session",
                json!({"purpose": "p", "name": "worker", "agent": "worker", "prompt": "do the work"}),
            )]);
        }
        if !has_tools && last_user.contains("[Reminder]") && !body.to_string().contains("\"role\":\"tool\"") {
            let parent = last_user.split("(to: \\\"").nth(1).unwrap().split("\\\"").next().unwrap().to_string();
            return Reply::Tools(vec![tool("r1", "send_message", json!({"purpose": "p", "to": parent, "message": "result: 42"}))]);
        }
        Reply::Text("ok".into())
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "spawn");
    let parent = session(&hub, &work, "boss", BUILD).await;
    prompt(&hub, &parent, "spawn a worker");
    wait_idle(&parent).await;
    let h2 = hub.clone();
    wait_until("child exists", TIMEOUT, move || h2.sessions().len() == 2).await;
    let child = hub
        .sessions()
        .into_iter()
        .find(|x| x.id != parent.id)
        .unwrap();
    // Child runs, stops without reporting, gets a reminder, then reports.
    wait_session(&parent, "parent got report", |s| {
        messages(s)
            .iter()
            .any(|m| m.raw_text().contains("result: 42"))
    })
    .await;
    wait_idle(&child).await;
    let cm = messages(&child);
    assert!(matches!(&cm[0].source, MessageSource::Spawn { from_name, .. } if from_name == "boss"));
    assert!(cm[0].raw_text().contains("do the work"));
    assert!(cm[0].raw_text().contains("report the result to \"boss\""));
    assert!(cm.iter().any(|m| m.source == MessageSource::Reminder));
    {
        let info = child.info();
        assert_eq!(info.parent.as_deref(), Some(parent.id.as_str()));
        assert!(info.must_report);
        assert_eq!(info.agent, WORKER);
        assert!(child.lock().reported);
    }
    // Worker agent can't spawn: no spawn tools sent for it.
    let worker_bodies: Vec<_> = m
        .bodies()
        .into_iter()
        .filter(|b| {
            b["messages"][1]["content"]
                .to_string()
                .contains("[Session created by")
        })
        .collect();
    assert!(!worker_bodies.is_empty());
    assert!(
        worker_bodies
            .iter()
            .all(|b| !b["tools"].to_string().contains("create_session"))
    );
    assert!(worker_bodies.iter().all(|b| {
        !b["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Agents available")
    }));

    wait_idle(&parent).await;
    // close_session refuses foreground sessions.
    child.lock().info.attached = 1;
    let e = ref_server::peers::run(
        &hub,
        &parent,
        "close_session",
        &json!({"session": "worker"}),
    )
    .await;
    assert!(e.is_error);
    assert_eq!(
        e.text,
        "Cannot close \"worker\": it is a foreground session (a user is attached)."
    );
    // Self close refused.
    let e = ref_server::peers::run(
        &hub,
        &parent,
        "close_session",
        &json!({"session": parent.id.clone()}),
    )
    .await;
    assert!(e.is_error);
    child.lock().info.attached = 0;
    let ok = ref_server::peers::run(
        &hub,
        &parent,
        "close_session",
        &json!({"session": "worker"}),
    )
    .await;
    assert!(!ok.is_error, "{}", ok.text);
    assert_eq!(hub.sessions().len(), 1);
    assert!(hub.store.exists(&child.id));
    // Name collision on create_session tool -> suffix.
    let r = ref_server::peers::run(
        &hub,
        &parent,
        "create_session",
        &json!({"name": "boss", "agent": WORKER, "prompt": "x", "must_report": false}),
    )
    .await;
    assert!(r.text.contains("\"boss-2\""), "{}", r.text);
    let r = ref_server::peers::run(
        &hub,
        &parent,
        "create_session",
        &json!({"name": "x", "agent": "nope", "prompt": "x"}),
    )
    .await;
    assert!(r.is_error);
}

#[tokio::test]
async fn history_list_read_and_resume_session() {
    let m = mock(Arc::new(|_, body| {
        let last_user = body["messages"]
            .as_array()
            .and_then(|arr| arr.iter().rev().find(|x| x["role"] == "user"))
            .map(|x| x["content"].to_string())
            .unwrap_or_default();
        if last_user.contains("follow up") {
            Reply::Text("resumed ok".into())
        } else {
            Reply::Text("done".into())
        }
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "history-peers");
    let boss = session(&hub, &work, "boss", BUILD).await;
    let friend = session(&hub, &work, "friend", BUILD).await;
    // Create two child sessions under `boss` and one user session `friend`, run turns, then close both children.
    let r1 = ref_server::peers::run(
        &hub,
        &boss,
        "create_session",
        &json!({"name": "child-one", "agent": WORKER, "prompt": "first task", "must_report": false}),
    )
    .await;
    assert!(!r1.is_error, "{}", r1.text);
    let r2 = ref_server::peers::run(
        &hub,
        &boss,
        "create_session",
        &json!({"name": "child-two", "agent": WORKER, "prompt": "second task", "must_report": false}),
    )
    .await;
    assert!(!r2.is_error, "{}", r2.text);
    wait_until("all 4 sessions exist", TIMEOUT, || {
        hub.sessions().len() == 4
    })
    .await;
    let child1 = hub
        .sessions()
        .into_iter()
        .find(|x| x.lock().info.name == "child-one")
        .unwrap();
    let child2 = hub
        .sessions()
        .into_iter()
        .find(|x| x.lock().info.name == "child-two")
        .unwrap();
    wait_idle(&child1).await;
    wait_idle(&child2).await;
    // Persist boss/friend too so history includes live sessions (live must win on duplicate id).
    ref_server::ops::persist(&hub, &boss);
    ref_server::ops::persist(&hub, &friend);
    // Close child1 and child2 so they exist only in history.
    let c1 = ref_server::peers::run(
        &hub,
        &boss,
        "close_session",
        &json!({"session": "child-one"}),
    )
    .await;
    assert!(!c1.is_error, "{}", c1.text);
    let c2 = ref_server::peers::run(
        &hub,
        &boss,
        "close_session",
        &json!({"session": "child-two"}),
    )
    .await;
    assert!(!c2.is_error, "{}", c2.text);
    assert_eq!(hub.sessions().len(), 2);

    // list_sessions default: live only.
    let live_only = ref_server::peers::run(&hub, &boss, "list_sessions", &json!({})).await;
    assert!(
        live_only.text.starts_with("2 live session(s):"),
        "{}",
        live_only.text
    );
    assert!(!live_only.text.contains("child-one"));

    // list_sessions with history: true merges live + history without duplicating live ids.
    let all = ref_server::peers::run(&hub, &boss, "list_sessions", &json!({"history": true})).await;
    assert!(!all.is_error, "{}", all.text);
    assert!(
        all.text.starts_with("4 session(s) (2 live, 2 history):"),
        "{}",
        all.text
    );
    assert!(all.text.contains("child-one") && all.text.contains("status closed — history"));
    assert!(all.text.contains("child-two"));
    assert_eq!(all.text.matches(&boss.id).count(), 2, "{}", all.text);

    // creator filter: "user", creator name, creator id.
    let by_user = ref_server::peers::run(
        &hub,
        &boss,
        "list_sessions",
        &json!({"history": true, "creator": "user"}),
    )
    .await;
    assert!(
        by_user
            .text
            .starts_with("2 session(s) (2 live, 0 history):"),
        "{}",
        by_user.text
    );
    assert!(by_user.text.contains("boss") && by_user.text.contains("friend"));
    let by_name = ref_server::peers::run(
        &hub,
        &friend,
        "list_sessions",
        &json!({"history": true, "creator": "boss"}),
    )
    .await;
    assert!(
        by_name
            .text
            .starts_with("2 session(s) (0 live, 2 history):"),
        "{}",
        by_name.text
    );
    assert!(by_name.text.contains("child-one") && by_name.text.contains("child-two"));
    let by_id = ref_server::peers::run(
        &hub,
        &friend,
        "list_sessions",
        &json!({"history": true, "creator": boss.id}),
    )
    .await;
    assert!(by_id.text.contains("child-one") && by_id.text.contains("child-two"));

    // read_session on a closed history session reads its messages without loading it into hub.
    let read_closed = ref_server::peers::run(
        &hub,
        &boss,
        "read_session",
        &json!({"session": "child-one"}),
    )
    .await;
    assert!(!read_closed.is_error, "{}", read_closed.text);
    assert!(
        read_closed.text.contains("first task"),
        "{}",
        read_closed.text
    );
    assert!(read_closed.text.contains("done"), "{}", read_closed.text);
    assert_eq!(
        hub.sessions().len(),
        2,
        "read_session must not load closed session into hub"
    );

    // resume_session without prompt reloads child-one.
    let res1 = ref_server::peers::run(
        &hub,
        &friend,
        "resume_session",
        &json!({"session": "child-one"}),
    )
    .await;
    assert!(!res1.is_error, "{}", res1.text);
    assert!(
        res1.text.contains("Resumed session \"child-one\""),
        "{}",
        res1.text
    );
    assert_eq!(hub.sessions().len(), 3);

    // Non-can_spawn agent (child-one is WORKER) is rejected.
    let live_child1 = hub.session(&child1.id).unwrap();
    let denied = ref_server::peers::run(
        &hub,
        &live_child1,
        "resume_session",
        &json!({"session": "child-two"}),
    )
    .await;
    assert!(denied.is_error, "{}", denied.text);

    // resume_session on an already-live session reports live status rather than erroring.
    let already = ref_server::peers::run(
        &hub,
        &boss,
        "resume_session",
        &json!({"session": "child-one"}),
    )
    .await;
    assert!(!already.is_error, "{}", already.text);
    assert!(already.text.contains("already live"), "{}", already.text);

    // resume_session with optional prompt reloads child-two and delivers the prompt.
    let res2 = ref_server::peers::run(
        &hub,
        &boss,
        "resume_session",
        &json!({"session": child2.id, "prompt": "please follow up"}),
    )
    .await;
    assert!(!res2.is_error, "{}", res2.text);
    assert!(
        res2.text.contains("Resumed session \"child-two\"")
            && res2.text.contains("Delivered prompt"),
        "{}",
        res2.text
    );
    let live_child2 = hub.session(&child2.id).unwrap();
    wait_session(&live_child2, "resumed session answers follow-up", |s| {
        messages(s)
            .iter()
            .any(|m| m.raw_text().contains("resumed ok"))
    })
    .await;
}

#[tokio::test]
async fn events_reach_attached_connection() {
    let (_m, hub, _, s) = run_turn(Arc::new(|_, _| Reply::Text("streamed".into())), "events").await;
    let conn = hello_conn(&hub);
    conn.lock().fg.insert(s.id.clone());
    prompt(&hub, &s, "hi");
    wait_idle(&s).await;
    let frames = conn.out.drain();
    let kinds: Vec<String> = frames
        .iter()
        .filter_map(|f| match f {
            ref_proto::ServerFrame::Event { event, .. } => Some(match event {
                SessionEvent::Message { .. } => "message",
                SessionEvent::Part { .. } => "part",
                SessionEvent::Delta { .. } => "delta",
                SessionEvent::Info { .. } => "info",
                _ => "other",
            }),
            _ => None,
        })
        .map(String::from)
        .collect();
    assert!(kinds.contains(&"delta".to_string()), "{kinds:?}");
    assert!(kinds.iter().filter(|k| *k == "message").count() >= 2);
}

#[tokio::test]
async fn load_from_history_marks_unfinished_tools_cancelled() {
    let (_m, hub, _, s) = run_turn(Arc::new(|_, _| Reply::Text("x".into())), "history").await;
    prompt(&hub, &s, "hi");
    wait_idle(&s).await;
    // Idle is not a write receipt. Cross the FIFO and verify the complete
    // physical tail without using the tolerant history loader.
    async fn saved(
        hub: &Arc<Hub>,
        s: &Session,
        expected: &[ref_proto::Message],
    ) -> Vec<HistoryRow> {
        let path = hub.opts.data_dir.join("ref.db");
        let store = hub.store.clone();
        let sid = s.id.clone();
        let rows = tokio::task::spawn_blocking(move || {
            assert!(store.flush().is_ok());
            let db = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap_or_else(|_| panic!("history reader"));
            let result = db.prepare(
                "SELECT seq,id,time,data,layout_meta FROM messages WHERE session_id=?1 ORDER BY seq",
            ).and_then(|mut query| {
                query.query_map([sid], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?.collect::<rusqlite::Result<Vec<HistoryRow>>>()
            });
            assert!(db.close().is_ok());
            result.unwrap_or_else(|_| panic!("history rows"))
        }).await.unwrap_or_else(|_| panic!("history worker"));
        assert!(rows.len() == expected.len());
        for (i, (seq, id, time, data, layout)) in rows.iter().enumerate() {
            let m = &expected[i];
            assert!(*seq == i as i64 && id == &m.id && *time == m.time);
            assert!(serde_json::from_str::<Value>(data).ok() == Some(json!(m)));
            let layout = layout.as_deref().expect("history layout");
            assert!(
                serde_json::from_str::<ref_proto::MessageLayoutMeta>(layout).ok()
                    == Some(ref_proto::compute_layout_meta(i as u64, m))
            );
        }
        rows
    }

    let mut expected = messages(&s);
    assert!(expected.last().is_some_and(|m| m.role == Role::Assistant
        && m.time_end.is_some()
        && m.error.is_none()
        && m.raw_text() == "x"));
    let before = saved(&hub, &s, &expected).await;
    let mut next = ref_server::session::new_message(
        Role::Assistant,
        MessageSource::Human,
        vec![Part::Tool {
            call_id: "c9".into(),
            name: "bash".into(),
            purpose: String::new(),
            input: json!({}),
            raw_input: "{}".into(),
            state: ToolState::Running,
            output: None,
            meta: None,
            images: vec![],
            time: 0,
            time_end: None,
            run_at: None,
            provider_data: None,
        }],
    );
    next.time_end = Some(next.time);
    assert!(!next.id.is_empty() && expected.iter().all(|m| m.id != next.id));
    {
        let mut st = s.lock();
        assert!(st.run.is_none() && st.queue.is_empty() && st.window_start_seq == 0);
        assert!(json!(st.messages) == json!(expected));
        st.messages.push(next.clone());
    }
    ref_server::ops::persist(&hub, &s);
    expected.push(next.clone());
    let after = saved(&hub, &s, &expected).await;
    assert!(after.starts_with(&before) && after.iter().filter(|row| row.1 == next.id).count() == 1);
    assert!(
        matches!(&next.parts[..], [Part::Tool { call_id, name, state: ToolState::Running,
        output: None, time_end: None, .. }] if call_id == "c9" && name == "bash")
    );
    assert!(
        hub.remove_session(&s.id)
            .is_some_and(|old| Arc::ptr_eq(&old, &s))
    );
    let loaded = ref_server::ops::get_or_load(&hub, &s.id)
        .await
        .unwrap_or_else(|_| panic!("reopen"));
    assert!(
        !Arc::ptr_eq(&s, &loaded)
            && hub
                .session(&s.id)
                .is_some_and(|live| Arc::ptr_eq(&live, &loaded))
    );
    assert!(loaded.info().live);
    assert!(matches!(
        tool_parts(&loaded).last().unwrap(),
        Part::Tool {
            state: ToolState::Cancelled,
            ..
        }
    ));
    let restored = messages(&loaded);
    assert!(restored.len() == expected.len());
    assert!(json!(&restored[..before.len()]) == json!(&expected[..before.len()]));
    let last = &restored[before.len()];
    assert!(last.id == next.id && last.time_end == next.time_end);
    assert!(
        matches!(&last.parts[..], [Part::Tool { call_id, name, state: ToolState::Cancelled,
        output: Some(output), time_end: Some(_), run_at: None, .. }]
        if call_id == "c9" && name == "bash" && output == "Cancelled by user.")
    );
    assert!(hub.store.close().is_ok());
}

#[tokio::test]
async fn retained_compaction_source_cannot_become_human() {
    use rusqlite::types::Value as SqlValue;

    // Same five columns as history_rows, but take the complete parent in the
    // same read transaction and explicitly close this independent reader.
    async fn image(hub: &Hub, s: &Session) -> (Vec<SqlValue>, Vec<HistoryRow>) {
        let store = hub.store.clone();
        let sid = s.id.clone();
        tokio::task::spawn_blocking(move || {
            assert!(store.flush().is_ok());
            let db = rusqlite::Connection::open_with_flags(
                &store.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            ).unwrap_or_else(|_| panic!("source reader"));
            let read = || -> rusqlite::Result<(Vec<SqlValue>, Vec<HistoryRow>)> {
                let tx = db.unchecked_transaction()?;
                let parent = tx.query_row(
                    "SELECT id,info,cwd,title,name,created_at,updated_at,extra,parent,pinned_at,closed_at,stashed_resume
                     FROM sessions WHERE id=?1",
                    [&sid], |r| (0..12).map(|i| r.get(i)).collect::<rusqlite::Result<Vec<SqlValue>>>(),
                )?;
                let mut query = tx.prepare(
                    "SELECT seq,id,time,data,layout_meta FROM messages WHERE session_id=?1 ORDER BY seq",
                )?;
                let rows = query.query_map([&sid], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?.collect::<rusqlite::Result<Vec<HistoryRow>>>()?;
                drop(query);
                tx.commit()?;
                Ok((parent, rows))
            };
            let result = read();
            assert!(db.close().is_ok());
            result.unwrap_or_else(|_| panic!("source rows"))
        }).await.unwrap_or_else(|_| panic!("source worker"))
    }

    async fn conflict(c: &Conn, sid: &str, frames: &mut Vec<ServerFrame>) {
        wait_until("source conflict", TIMEOUT, || {
            frames.extend(checked_drain(c));
            frames.iter().any(|f| {
                matches!(f, ServerFrame::Event {
                session_id, event: SessionEvent::Error { text }
            } if session_id == sid && text == SAVE_CONFLICT)
            })
        })
        .await;
    }

    for case in ["ordinary", "checked", "unchanged"] {
        let (mock, hub, _, s) =
            run_turn(Arc::new(|_, _| Reply::Text("unused".into())), "source").await;
        let conn = attached_conn(&hub, &s).await;
        {
            let c = conn.lock();
            assert!(c.hello && !c.readonly && c.fg.contains(&s.id));
        }
        let mut original = history_text("sticky-probe");
        assert!(original.role == Role::User && original.source == MessageSource::Human);
        assert!(!original.id.is_empty() && original.goal_context.is_none());
        original.source = MessageSource::Compaction;
        {
            let mut st = s.lock();
            assert!(st.messages.is_empty() && st.queue.is_empty() && st.run.is_none());
            assert!(st.window_start_seq == 0 && st.info.goal.is_none() && !st.closed);
            st.messages.push(original.clone());
        }
        ref_server::ops::persist(&hub, &s);
        let before = image(&hub, &s).await;
        assert!(before.0[0] == SqlValue::Text(s.id.clone()) && before.0[10] == SqlValue::Null);
        let [(seq, id, time, data, Some(layout))] = before.1.as_slice() else {
            panic!("single source row")
        };
        assert!(*seq == 0 && id == &original.id && *time == original.time);
        assert!(serde_json::from_str::<Value>(data).ok() == Some(json!(original)));
        assert!(
            serde_json::from_str::<ref_proto::MessageLayoutMeta>(layout).ok()
                == Some(ref_proto::compute_layout_meta(0, &original))
        );
        let saved = hub
            .store
            .load(&s.id)
            .unwrap_or_else(|_| panic!("read source"));
        assert!(saved.window_start_seq == 0 && saved.info.closed_at.is_none());
        assert!(json!(saved.messages) == json!([original]));
        let mut frames = checked_drain(&conn);
        assert!(!frames.iter().any(|f| matches!(
            f,
            ServerFrame::Event {
                event: SessionEvent::Error { .. } | SessionEvent::Closed,
                ..
            }
        ) || matches!(f, ServerFrame::Toast { text, .. } if text == SAVE_CONFLICT)));

        let control = case == "unchanged";
        let mut draft = original.clone();
        if !control {
            draft.source = MessageSource::Human;
        }
        {
            let mut st = s.lock();
            assert!(
                hub.session(&s.id)
                    .is_some_and(|live| Arc::ptr_eq(&live, &s))
            );
            assert!(
                !st.closed
                    && st.info.closed_at.is_none()
                    && st.run.is_none()
                    && st.queue.is_empty()
            );
            assert!(st.window_start_seq == 0 && json!(st.messages) == json!([original]));
            if !control {
                st.messages[0].source = MessageSource::Human;
            }
            assert!(json!(st.messages) == json!([draft]));
        }
        if case != "checked" {
            ref_server::ops::persist(&hub, &s);
            assert!(image(&hub, &s).await == before);
            if !control {
                // No Close has been issued: only the ordinary save can have failed.
                conflict(&conn, &s.id, &mut frames).await;
            }
        }
        let request = Request::Close {
            session_id: s.id.clone(),
        };
        // Finish strictly before Close's own 10s deadline, even on a late ready poll.
        let limit = TIMEOUT / 2;
        let t0 = std::time::Instant::now();
        let d = t0 + limit;
        let first =
            tokio::time::timeout_at(d.into(), ref_server::api::handle(&hub, &conn, request)).await;
        let t1 = std::time::Instant::now();
        assert!(first.is_ok() && t0 <= t1 && t1 < d, "source close deadline");
        let result = first.unwrap_or_else(|_| panic!("source close"));
        if control {
            assert!(result.is_ok() && hub.session(&s.id).is_none());
            let after = image(&hub, &s).await;
            let st = s.lock();
            assert!(st.closed && st.info.closed_at.is_some());
            assert!(after.0[10] == SqlValue::from(st.info.closed_at) && after.1 == before.1);
        } else {
            assert!(matches!(result, Err(e) if e.message == SAVE_CONFLICT && e.code.is_none()));
            if case == "checked" {
                conflict(&conn, &s.id, &mut frames).await;
            }
            assert!(
                hub.session(&s.id)
                    .is_some_and(|live| Arc::ptr_eq(&live, &s))
            );
            {
                let st = s.lock();
                assert!(!st.closed && st.info.closed_at.is_none() && st.window_start_seq == 0);
                assert!(
                    json!(st.messages) == json!([draft]) && st.queue.is_empty() && st.run.is_none()
                );
            }
            assert!(conn.lock().fg.contains(&s.id));
            frames.extend(checked_drain(&conn));
            assert!(
                !frames
                    .iter()
                    .any(|f| matches!(f, ServerFrame::Toast { text, .. } if text == SAVE_CONFLICT))
            );
            let copy = call(&hub, &conn, attach_request(&s, Some(1))).await;
            assert!(copy["snapshot"]["messages"] == json!([draft]));
            assert!(
                hub.session(&s.id)
                    .is_some_and(|live| Arc::ptr_eq(&live, &s))
            );
            assert!(image(&hub, &s).await == before);
        }
        frames.extend(checked_drain(&conn));
        assert_eq!(
            frames
                .iter()
                .filter(|f| matches!(f, ServerFrame::Event {
            session_id, event: SessionEvent::Closed
        } if session_id == &s.id))
                .count(),
            usize::from(control)
        );
        assert_eq!(
            frames
                .iter()
                .filter(|f| matches!(f, ServerFrame::Event {
            session_id, event: SessionEvent::Error { text }
        } if session_id == &s.id && text == SAVE_CONFLICT))
                .count(),
            usize::from(!control)
        );
        if !control {
            assert!(
                !frames
                    .iter()
                    .any(|f| matches!(f, ServerFrame::HistoryChanged {
                change: Some(ref_proto::HistoryChange::Upserted { session }), ..
            } if session.id == s.id))
            );
            assert!(frames.iter().any(|f| matches!(f, ServerFrame::Toast {
                level: ref_proto::ToastLevel::Warn, text
            } if text == SAVE_CONFLICT)));
        }
        assert!(mock.count() == 0 && mock.titles().is_empty());
        hub.remove_conn(conn.id);
        assert!(hub.store.close().is_ok());
    }
}

#[tokio::test]
async fn auto_compaction_when_threshold_reached() {
    auto_compaction_with("autocompact", |cfg| cfg.compaction.threshold = 500.0).await;
}

/// The model's own `limit.threshold` decides, whatever the global threshold says.
#[tokio::test]
async fn auto_compaction_uses_the_model_threshold() {
    auto_compaction_with("autocompact-model", |cfg| {
        cfg.compaction.threshold = 1_000_000.0;
        let models = &mut cfg.providers.get_mut("mock").unwrap().models;
        models.get_mut("m").unwrap().threshold = Some(500.0);
    })
    .await;
}

/// Two prompts; the second one compacts first because the context passed 500 tokens.
async fn auto_compaction_with(tag: &str, configure: impl FnOnce(&mut ref_config::Config)) {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Text("first".into()),
        1 => Reply::Text("## Goal\n- auto summary".into()),
        _ => Reply::Text("second".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    configure(&mut cfg);
    let (hub, work) = hub(cfg, tag);
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "one");
    wait_idle(&s).await;
    assert_eq!(s.info().context.auto, 500);
    prompt(&hub, &s, "two");
    wait_idle(&s).await;
    let msgs = messages(&s);
    // [one, first, summary, two, second]: the summary goes before the prompt being answered.
    assert_eq!(msgs.len(), 5, "{msgs:#?}");
    assert_eq!(msgs[2].source, MessageSource::Compaction);
    assert!(msgs[2].raw_text().contains("auto summary"));
    assert_eq!(msgs[3].raw_text(), "two");
    assert_eq!(last_text(&s), "second");
    let b = m.bodies();
    assert!(
        b[1].to_string()
            .contains("Summarize the conversation above")
    );
    assert!(!b[1].to_string().contains("\"two\""));
    // Consecutive user messages are merged by the chat converter: summary + "two".
    let third = non_system(&b[2]);
    assert_eq!(third.len(), 1, "{third:#?}");
    let c = third[0]["content"].as_str().unwrap();
    assert!(
        c.starts_with("[Context compacted.") && c.contains("auto summary") && c.ends_with("two"),
        "{c}"
    );
}

#[tokio::test]
async fn undo_last_prompt_or_from_given_message() {
    let (_m, hub, _, s) = run_turn(Arc::new(|_, _| Reply::Text("reply".into())), "undo").await;
    for p in ["one", "two", "three"] {
        prompt(&hub, &s, p);
        wait_idle(&s).await;
    }
    assert_eq!(messages(&s).len(), 6);
    let conn = hello_conn(&hub);
    // Default: the last human prompt and everything after it.
    let r = call(&hub, &conn, undo_request(&s, None)).await;
    assert_eq!(r["text"], "three");
    assert_eq!(messages(&s).len(), 4);
    // From a specific message: removes it and everything after.
    let first = messages(&s)[0].id.clone();
    let r = call(&hub, &conn, undo_request(&s, Some(first.clone()))).await;
    assert_eq!(r["text"], "one");
    assert!(messages(&s).is_empty());
    assert!(hub.store.load(&s.id).unwrap().messages.is_empty());
    let e = ref_server::api::handle(&hub, &conn, undo_request(&s, Some(first))).await;
    assert!(e.is_err());
}

#[tokio::test]
async fn todo_tool_replaces_list_and_validates() {
    let (_m, hub, _, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Tools(vec![tool(
                "t1",
                "todo",
                json!({"purpose": "p", "todos": [
                    {"content": "Read code", "status": "completed"},
                    {"content": "Fix bug", "status": "in_progress"},
                    {"content": "Run tests", "status": "pending"}
                ]}),
            )]),
            1 => Reply::Tools(vec![tool(
                "t2",
                "todo",
                json!({"purpose": "p", "todos": [{"content": "x", "status": "bogus"}]}),
            )]),
            _ => Reply::Text("done".into()),
        }),
        "todo",
    )
    .await;
    prompt(&hub, &s, "go");
    wait_idle(&s).await;
    let todos = s.info().todos;
    assert_eq!(todos.len(), 3, "invalid update must not replace the list");
    assert_eq!(todos[1].content, "Fix bug");
    assert_eq!(todos[1].status, ref_proto::TodoStatus::InProgress);
    let parts = tool_parts(&s);
    match (&parts[0], &parts[1]) {
        (
            Part::Tool {
                output: Some(a),
                state: sa,
                ..
            },
            Part::Tool {
                output: Some(b),
                state: sb,
                ..
            },
        ) => {
            assert_eq!(*sa, ToolState::Done);
            assert!(
                a.starts_with("Todo list updated (1/3 completed):") && a.contains("[~] Fix bug"),
                "{a}"
            );
            assert_eq!(*sb, ToolState::Error);
            assert!(b.contains("invalid"), "{b}");
        }
        _ => panic!(),
    }
    assert_eq!(last_text(&s), "done");
    // Persisted with the session info.
    assert_eq!(hub.store.load(&s.id).unwrap().info.todos.len(), 3);
}

#[tokio::test]
async fn set_cwd_switches_directory_and_tells_the_model() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Hang("thinking".into()),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "cwd");
    std::fs::create_dir_all(work.join("sub dir")).unwrap();
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);
    let set = |path: &str| ref_proto::Request::SetCwd {
        session_id: s.id.clone(),
        path: path.into(),
    };
    let old = s.info().cwd;

    // Busy: rejected, nothing changes.
    prompt(&hub, &s, "go");
    wait_session(&s, "partial text", |s| last_text(s) == "thinking").await;
    let e = ref_server::api::handle(&hub, &conn, set("sub dir"))
        .await
        .unwrap_err();
    assert!(e.message.contains("busy"), "{e}");
    ref_server::engine::abort(&hub, &s, true);
    wait_idle(&s).await;
    let calls = m.count();

    // Relative to the current directory; a reminder is appended without an LLM turn.
    let r = call(&hub, &conn, set("sub dir")).await;
    let new = dunce::canonicalize(work.join("sub dir"))
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert_eq!(r["session"]["cwd"], json!(new));
    assert_eq!(s.info().cwd, new);
    let last = messages(&s).last().cloned().unwrap();
    assert_eq!(last.source, MessageSource::Reminder);
    assert!(
        last.raw_text().contains(&old) && last.raw_text().contains(&new),
        "{}",
        last.raw_text()
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(m.count(), calls, "no LLM turn");
    assert_eq!(s.info().status, SessionStatus::Idle);
    assert_eq!(hub.store.load(&s.id).unwrap().info.cwd, new, "persisted");

    // Same directory again: no second reminder. Missing directory: error.
    let n = messages(&s).len();
    call(&hub, &conn, set(".")).await;
    assert_eq!(messages(&s).len(), n);
    let e = ref_server::api::handle(&hub, &conn, set("missing"))
        .await
        .unwrap_err();
    assert!(e.message.contains("does not exist"), "{e}");
    assert!(
        ref_server::api::handle(&hub, &conn, set("  "))
            .await
            .is_err()
    );

    // The next turn sees the new directory in the system prompt and the reminder.
    prompt(&hub, &s, "next");
    wait_idle(&s).await;
    let body = m
        .bodies()
        .into_iter()
        .rev()
        .find(|b| b.get("tools").is_some())
        .unwrap();
    let all = body["messages"].to_string();
    // The body is JSON text, where Windows backslashes are escaped.
    let new_json = serde_json::to_string(&new).unwrap();
    let new_json = new_json.trim_matches('"');
    assert!(
        body["messages"][0]["content"]
            .to_string()
            .contains(new_json),
        "system prompt uses the new cwd"
    );
    assert!(all.contains("changed the working directory"), "{all}");
}

#[tokio::test]
async fn set_cwd_before_first_message_skips_reminder() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "cwd-empty");
    std::fs::create_dir_all(work.join("sub").join("sub2")).unwrap();
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);
    let set = |path: &str| Request::SetCwd {
        session_id: s.id.clone(),
        path: path.into(),
    };

    // Before any message: cwd updates without appending a reminder or persisting an empty session.
    let r = call(&hub, &conn, set("sub")).await;
    let sub = dunce::canonicalize(work.join("sub"))
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert_eq!(r["session"]["cwd"], json!(sub));
    assert_eq!(s.info().cwd, sub);
    assert!(messages(&s).is_empty(), "no reminder on empty session");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(m.count(), 0, "no LLM turn");
    assert!(
        hub.store.load(&s.id).is_err(),
        "empty session is not persisted"
    );

    // First prompt sees the new cwd in the system prompt and no cwd-change reminder.
    prompt(&hub, &s, "hi");
    wait_idle(&s).await;
    let body = m
        .bodies()
        .into_iter()
        .find(|b| b.get("tools").is_some())
        .unwrap();
    let sub_json = serde_json::to_string(&sub).unwrap();
    let sub_json = sub_json.trim_matches('"');
    assert!(
        body["messages"][0]["content"]
            .to_string()
            .contains(sub_json),
        "system prompt uses the new cwd"
    );
    let all = body["messages"].to_string();
    assert!(!all.contains("changed the working directory"), "{all}");

    // After the first turn, SetCwd appends a reminder and persists the new cwd.
    let r = call(&hub, &conn, set("sub2")).await;
    let sub2 = dunce::canonicalize(work.join("sub").join("sub2"))
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert_eq!(r["session"]["cwd"], json!(sub2));
    assert_eq!(s.info().cwd, sub2);
    let last = messages(&s).last().cloned().unwrap();
    assert_eq!(last.source, MessageSource::Reminder);
    assert!(
        last.raw_text().contains(&sub) && last.raw_text().contains(&sub2),
        "{}",
        last.raw_text()
    );
    assert_eq!(hub.store.load(&s.id).unwrap().info.cwd, sub2, "persisted");
}

#[tokio::test]
async fn queue_changes_reach_attached_connection() {
    let (_m, hub, work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Hang("working".into()),
            _ => Reply::Text("done".into()),
        }),
        "queue-ev",
    )
    .await;
    let peer = session(&hub, &work, "worker", "build").await;
    let conn = hello_conn(&hub);
    conn.lock().fg.insert(s.id.clone());
    prompt(&hub, &s, "go");
    wait_session(&s, "streaming", |s| last_text(s) == "working").await;
    let queues = |conn: &Arc<ref_server::hub::Conn>| -> Vec<Vec<(String, MessageSource)>> {
        conn.out
            .drain()
            .into_iter()
            .filter_map(|f| match f {
                ref_proto::ServerFrame::Event {
                    event: SessionEvent::Queue { messages },
                    ..
                } => Some(
                    messages
                        .iter()
                        .map(|m| (m.raw_text(), m.source.clone()))
                        .collect(),
                ),
                _ => None,
            })
            .collect()
    };
    let _ = queues(&conn);
    // A peer message and a human prompt while busy: each push is announced with the whole queue.
    let (mid, queued) = ref_server::peers::deliver(&hub, &peer, &s, "from the worker");
    assert!(queued);
    prompt(&hub, &s, "and me");
    let q = queues(&conn);
    assert_eq!(q.len(), 2, "{q:?}");
    assert_eq!(q[1].len(), 2);
    assert!(
        q[1][0].0.contains("from the worker")
            && matches!(&q[1][0].1, MessageSource::Peer { from_name, msg_id, .. } if from_name == "worker" && *msg_id == mid)
    );
    assert_eq!(q[1][1], ("and me".to_string(), MessageSource::Human));
    // The snapshot lists every source too.
    let r = call(&hub, &conn, attach_request(&s, None)).await;
    assert_eq!(r["snapshot"]["queued"].as_array().unwrap().len(), 2);
    // Abort: the queue is delivered at the end of the run and announced as empty.
    let _ = conn.out.drain();
    ref_server::engine::abort(&hub, &s, true);
    wait_idle(&s).await;
    let q = queues(&conn);
    assert!(q.last().is_some_and(|l| l.is_empty()), "{q:?}");
}

#[tokio::test]
async fn user_abort_restarts_when_spawn_task_is_queued() {
    let (_m, hub, _work, s) = run_turn(
        Arc::new(|n, _| match n {
            0 => Reply::Hang("working".into()),
            _ => Reply::Text("spawn handled".into()),
        }),
        "abort-spawn-queue",
    )
    .await;
    prompt(&hub, &s, "initial");
    wait_session(&s, "streaming", |s| last_text(s) == "working").await;

    let spawn_msg = ref_server::session::user_message(
        MessageSource::Spawn {
            from_id: "ses_parent".into(),
            from_name: "parent".into(),
        },
        "spawned task".into(),
        vec![],
    );
    assert!(ref_server::engine::submit(&hub, &s, spawn_msg));

    ref_server::engine::abort(&hub, &s, true);
    wait_idle(&s).await;

    let msgs = messages(&s);
    assert!(msgs.iter().any(
        |m| matches!(&m.source, MessageSource::Spawn { .. }) && m.raw_text() == "spawned task"
    ));
    assert_eq!(last_text(&s), "spawn handled");
}

// The attachment worker pool is process-wide and intentionally returns Busy
// rather than queuing. Keep independent fixtures out of one another's slots.
static ATTACHMENT_FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const ECHO_MARKER: &str = "private-echo-b7d259cf";

fn private_needles(hub: &Hub, image: &ImageData) -> Vec<String> {
    use sha2::{Digest, Sha256};

    let path = original_path(hub, image);
    let uri = reqwest::Url::from_file_path(&path).unwrap();
    let hash = format!(
        "{:x}",
        Sha256::digest(STANDARD.decode(&image.data).unwrap())
    );
    let mut needles = vec![
        path.to_string_lossy().into_owned(),
        uri.to_string(),
        hash.clone(),
        hash[4..].to_owned(),
        image.data.clone(),
        ECHO_MARKER.into(),
    ];
    const FRAGMENT: usize = 16;
    for value in [&hash, &image.data] {
        let last = value.len() - FRAGMENT;
        for start in [0, last / 2, last] {
            needles.push(value[start..start + FRAGMENT].into());
        }
    }
    needles
}

fn private_violation(text: &str, needles: &[String]) -> Option<&'static str> {
    use percent_encoding::percent_decode_str;

    let decoded = percent_decode_str(text).decode_utf8_lossy();
    let normalized = decoded
        .replace("\\/", "/")
        .replace("\\\\", "\\")
        .replace('\\', "/");
    if normalized.contains("blob:v1:") {
        return Some("private reference");
    }
    if normalized.contains("file:///") {
        return Some("private URI");
    }
    for needle in needles {
        let escaped = json!(needle).to_string();
        let escaped = &escaped[1..escaped.len() - 1];
        if text.contains(escaped) {
            return Some("escaped private material");
        }
        if normalized.contains(&needle.replace('\\', "/")) {
            return Some("private material");
        }
    }
    None
}

fn assert_private(text: &str, needles: &[String]) {
    if let Some(reason) = private_violation(text, needles) {
        panic!("{reason}");
    }
}

fn vision_config(m: &Mock) -> ref_config::Config {
    let mut cfg = config(&m.url);
    cfg.providers
        .get_mut("mock")
        .unwrap()
        .models
        .get_mut("m")
        .unwrap()
        .images = true;
    cfg
}

fn tiny_png(color: u8) -> ImageData {
    let pixels = image::RgbImage::from_pixel(8, 4, image::Rgb([color, 40, 70]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(pixels)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    ImageData::new("image/png", STANDARD.encode(bytes.into_inner()))
}

fn image_prompt(s: &Session, text: &str, images: &[ImageData]) -> Request {
    Request::Prompt {
        session_id: s.id.clone(),
        text: text.into(),
        images: images.to_vec(),
    }
}

fn get_attachment(s: &Session, mid: &str) -> Request {
    Request::GetImage {
        session_id: s.id.clone(),
        image_id: ref_proto::image_id(mid, 1, 0),
    }
}

fn original_path(hub: &Hub, image: &ImageData) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    let hash = format!(
        "{:x}",
        Sha256::digest(STANDARD.decode(&image.data).unwrap())
    );
    hub.opts
        .data_dir
        .join("attachments")
        .join(&hash[..2])
        .join(&hash[2..4])
        .join(format!("{}.png", &hash[4..]))
}

fn check_original(hub: &Hub, s: &Arc<Session>, original: &ImageData) {
    let bytes = STANDARD.decode(&original.data).unwrap();
    let path = original_path(hub, original);
    assert!(std::fs::read(path).unwrap() == bytes);
    let live = messages(s);
    let saved = hub
        .store
        .load(&s.id)
        .unwrap_or_else(|_| panic!("saved history unavailable"));
    for history in [&live, &saved.messages] {
        let images = history[0].prompt_images();
        let image = &images[0].image;
        assert!(image.is_stub());
        assert!(image.id.as_deref().unwrap().starts_with("blob:v1:"));
        assert_eq!(image.size, Some(bytes.len() as u64));
        let json = serde_json::to_string(history).unwrap();
        assert!(!json.contains(&original.data) && !json.contains("file:///"));
    }
}

fn api_config(m: &Mock, api: ApiKind, vision: bool) -> ref_config::Config {
    let mut cfg = config(&m.url);
    let provider = cfg.providers.get_mut("mock").unwrap();
    let name = match api {
        OpenAIChat => "chat",
        OpenAIResponses => "responses",
        Anthropic => "anthropic",
    };
    provider.api = Some(name.into());
    provider.models.get_mut("m").unwrap().images = vision;
    cfg
}

fn api_success(api: ApiKind) -> Reply {
    let events = match api {
        OpenAIChat => return Reply::Text("ok".into()),
        OpenAIResponses => vec![
            json!({"type":"response.output_item.added","output_index":0,
                   "item":{"type":"message","id":"a","role":"assistant","content":[]}}),
            json!({"type":"response.output_text.delta","output_index":0,"delta":"ok"}),
            json!({"type":"response.output_item.done","output_index":0,
                   "item":{"type":"message","id":"a","role":"assistant",
                           "content":[{"type":"output_text","text":"ok"}]}}),
            json!({"type":"response.completed","response":{"status":"completed"}}),
        ],
        Anthropic => vec![
            json!({"type":"message_start","message":{"role":"assistant","content":[]}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ],
    };
    Reply::RawSse(events.iter().map(|ev| format!("data: {ev}\n\n")).collect())
}

// (options, path eligibility, final thinking, final max_tokens, final tool_choice).
// Keep these expectations independent of the empty-message builder control.
fn thinking_cases() -> [(Value, bool, Value, u64, Value); 10] {
    let enabled = |n: Value| json!({"type":"enabled","budget_tokens":n});
    let adaptive = json!({"type":"adaptive"});
    let auto = json!({"type":"auto"});
    [
        (
            json!({"body":{"thinking":enabled(json!(false))}}),
            false,
            enabled(json!(false)),
            32000,
            auto.clone(),
        ),
        (
            json!({"body":{"thinking":{"type":"enabled"}}}),
            false,
            json!({"type":"enabled"}),
            32000,
            auto.clone(),
        ),
        (
            json!({"thinking":{"type":"enabled","budgetTokens":2048},
                   "body":{"thinking":adaptive}}),
            false,
            json!({"type":"adaptive","budget_tokens":2048}),
            32000,
            auto.clone(),
        ),
        (
            json!({"extraBody":{"thinking":enabled(json!(1024))},"body":{"thinking":adaptive}}),
            false,
            json!({"type":"adaptive","budget_tokens":1024}),
            32000,
            auto.clone(),
        ),
        (
            json!({"body":{"thinking":enabled(json!(1024)),"max_tokens":1024}}),
            false,
            enabled(json!(1024)),
            1024,
            auto.clone(),
        ),
        (
            json!({"body":{"thinking":{"type":"adaptive","display":false}}}),
            false,
            json!({"type":"adaptive","display":false}),
            32000,
            auto.clone(),
        ),
        (
            json!({"body":{"thinking":enabled(json!(1024)),"max_tokens":1025,"tool_choice":auto}}),
            true,
            enabled(json!(1024)),
            1025,
            auto.clone(),
        ),
        (
            json!({"thinking":{"type":"enabled"}}),
            true,
            enabled(json!(16384)),
            32000,
            auto.clone(),
        ),
        (
            json!({"effort":"high","disableParallelToolUse":true}),
            true,
            json!({"type":"adaptive","display":"summarized"}),
            32000,
            json!({"type":"auto","disable_parallel_tool_use":true}),
        ),
        (
            json!({"extraBody":{"thinking":enabled(json!(false))},
                   "body":{"thinking":enabled(json!(2048))}}),
            true,
            enabled(json!(2048)),
            32000,
            auto,
        ),
    ]
}

fn wire_cases(api: ApiKind, mut read: Value) -> Vec<(Value, bool)> {
    let force = |name: &str| match api {
        OpenAIChat => json!({"type":"function","function":{"name":name}}),
        OpenAIResponses => json!({"type":"function","name":name}),
        Anthropic => json!({"type":"tool","name":name}),
    };
    let mut fake = read.clone();
    match api {
        OpenAIChat => fake["function"]["parameters"] = json!({}),
        OpenAIResponses => fake["parameters"] = json!({}),
        Anthropic => {
            fake["input_schema"] = json!({});
            read["cache_control"] = json!({"type":"ephemeral"});
        }
    }
    let none = if api == Anthropic {
        json!({"type":"none"})
    } else {
        json!("none")
    };
    let mut cases = vec![
        (json!({}), true),
        (json!({"body":{"tools":[read]}}), true),
        (json!({"extraBody":{"tool_choice":force("read")}}), true),
        (json!({"body":{"temperature":0.3}}), true),
        (
            json!({"extraBody":{"tools":[]},"body":{"tools":[read]}}),
            true,
        ),
        (json!({"extraBody":{"tools":[]}}), false),
        (json!({"body":{"tools":null}}), false),
        (json!({"body":{"tools":[fake]}}), false),
        (json!({"body":{"tools":[read,read]}}), false),
        (json!({"extraBody":{"tool_choice":none}}), false),
        (json!({"body":{"tool_choice":null}}), false),
        (
            json!({"body":{"tool_choice":force("context_window")}}),
            false,
        ),
        (json!({"body":{"tool_choice":{"type":"function"}}}), false),
        (
            json!({"extraBody":{"tools":[read]},"body":{"tools":[]}}),
            false,
        ),
        (
            json!({"body":{"tools":[]},"extraBody":{"tools":[read]}}),
            api != Anthropic,
        ),
        (json!({"tools":[]}), api == Anthropic),
    ];
    if api == Anthropic {
        cases.extend([
            (json!({"disableParallelToolUse":true}), true),
            (json!({"body":{"tool_choice":{"type":"any"}}}), true),
            (json!({"body":{"thinking":{"type":"adaptive"}}}), true),
            (json!({"body":{"tool_choice":"auto"}}), false),
            (
                json!({"extraBody":{"tool_choice":force("read")},
                    "body":{"tool_choice":{"type":"auto"}}}),
                false,
            ),
            (
                json!({"body":{"thinking":{"type":"adaptive"},"tool_choice":force("read")}}),
                false,
            ),
            (
                json!({"body":{"thinking":{"type":"enabled","budget_tokens":1024},
                            "tool_choice":{"type":"any"}}}),
                false,
            ),
        ]);
        cases.extend(thinking_cases().map(|(options, allow, ..)| (options, allow)));
    } else {
        cases.extend([
            (json!({"parallelToolCalls":false}), true),
            (json!({"tool_choice":"required"}), true),
            (json!({"toolChoice":"none"}), false),
            (json!({"function_call":"none"}), false),
        ]);
        for (name, allow) in [("read", true), ("context_window", false)] {
            let list = json!({"mode":"auto","tools":[force(name)]});
            let choice = if api == OpenAIChat {
                json!({"type":"allowed_tools","allowed_tools":list})
            } else {
                json!({"type":"allowed_tools","mode":"auto","tools":list["tools"]})
            };
            cases.push((json!({"body":{"tool_choice":choice}}), allow));
        }
    }
    cases
}

// Recover the ordered host definitions from an unmodified, real request. No
// private engine or resolver entry point is needed for the empty-message control.
fn wire_shell(api: ApiKind, s: &Session, baseline: &Value) -> ref_llm::Request {
    let tools = baseline["tools"].as_array().unwrap();
    if api == Anthropic {
        assert!(tools.last().unwrap()["cache_control"] == json!({"type":"ephemeral"}));
    }
    let tools = tools
        .iter()
        .map(|tool| {
            let def = if api == OpenAIChat {
                &tool["function"]
            } else {
                tool
            };
            let schema = if api == Anthropic {
                "input_schema"
            } else {
                "parameters"
            };
            ref_llm::ToolDef {
                name: def["name"].as_str().unwrap().into(),
                description: def["description"].as_str().unwrap().into(),
                parameters: def[schema].clone(),
            }
        })
        .collect();
    ref_llm::Request {
        system: s.lock().system.clone().unwrap(),
        messages: vec![],
        tools,
        session_id: s.id.clone(),
    }
}

fn wire_control(api: ApiKind, vision: bool, shell: &ref_llm::Request, options: &Value) -> Value {
    let provider = ref_llm::Provider {
        id: "mock".into(),
        api,
        base_url: "http://127.0.0.1".into(),
        api_key: None,
        headers: Default::default(),
        proxy: ref_llm::ProxySetting::Direct,
        set_cache_key: api == OpenAIResponses,
        chunk_timeout: TIMEOUT,
    };
    let model = ref_llm::Model {
        id: "m".into(),
        context: MOCK_CONTEXT,
        output: 0,
        images: vision,
        reasoning: false,
        options: options.as_object().unwrap().clone(),
        temperature: None,
        top_p: None,
    };
    ref_llm::build_body(&provider, &model, shell).unwrap_or_else(|_| panic!("wire control failed"))
}

const WIRE_TEXT: &str = "file:user-authored [Image 7] then [Image 2]";

fn wire_slots(body: &Value, hub: &Hub, images: &[ImageData], vision: bool, allow: bool) -> bool {
    let text = body.to_string();
    assert!(text.contains(WIRE_TEXT) && !text.contains("blob:v1:"));
    let mut rest = text.as_str();
    let mut matches = text.matches("file:///").count() == if allow { 2 } else { 0 };
    for (i, image) in images.iter().enumerate() {
        assert_eq!(text.matches(&image.data).count(), usize::from(vision));
        if i > 0 && allow {
            let prefix = format!("![image{}](", [2, 7][i - 1]);
            let Some((_, marker)) = rest.split_once(&prefix) else {
                return false;
            };
            let (uri, after) = marker.split_once(')').expect("closed marker");
            let path = reqwest::Url::parse(uri).unwrap().to_file_path().unwrap();
            matches &= path == dunce::canonicalize(original_path(hub, image)).unwrap();
            rest = after;
        }
        if vision {
            rest = rest.split_once(&image.data).expect("ordered visual slot").1;
        }
    }
    let omitted = if vision {
        0
    } else if allow {
        1
    } else {
        images.len()
    };
    matches && text.matches("[image omitted:").count() == omitted
}

const WIRE_VARIANT: &str = "wire";

fn wire_options(mut cfg: ref_config::Config, layer: u8, options: &Value) -> ref_config::Config {
    let provider = cfg.providers.get_mut("mock").unwrap();
    let model = provider.models.get_mut("m").unwrap();
    let values = options.as_object().unwrap().clone();
    match layer {
        0 => model.options = values,
        1 => cfg.agents.get_mut(BUILD).unwrap().options = values,
        _ => {
            // Override lower-priority values without reordering body vs extraBody.
            if options.pointer("/body/tools").is_some() && !values.contains_key("extraBody") {
                model.options = json!({"body":{"tools":null}}).as_object().unwrap().clone();
                cfg.agents.get_mut(BUILD).unwrap().options =
                    json!({"body":{"tools":[]}}).as_object().unwrap().clone();
            }
            *model.variants.get_mut(WIRE_VARIANT).unwrap() = values;
        }
    }
    cfg
}

async fn wire_matrix(api: ApiKind, vision: bool) -> usize {
    let m = mock(Arc::new(move |_, _| api_success(api))).await;
    let mut base = api_config(&m, api, vision);
    base.model.as_mut().unwrap().variant = Some(WIRE_VARIANT.into());
    let provider = base.providers.get_mut("mock").unwrap();
    let model = provider.models.get_mut("m").unwrap();
    model
        .variants
        .insert(WIRE_VARIANT.into(), Default::default());
    let live = Arc::new(std::sync::Mutex::new(base.clone()));
    let (hub, work) = hub_with(base.clone(), "wire", |opts| {
        let live = live.clone();
        opts.retry_limit = Some(1);
        opts.config_loader = Arc::new(move |_| live.lock().unwrap().clone());
    });
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);
    let images = [tiny_png(80), tiny_png(81), tiny_png(82)];
    s.lock().messages.push(ref_server::session::user_message(
        MessageSource::Human,
        "legacy".into(),
        vec![images[0].clone()],
    ));
    call(&hub, &conn, image_prompt(&s, WIRE_TEXT, &images[1..])).await;
    wait_idle(&s).await;
    assert!(last_text(&s) == "ok" && s.info().last_error.is_none());
    assert_eq!(m.count(), 1);
    let baseline = m.bodies.lock().unwrap().pop().unwrap();
    assert!(wire_slots(&baseline, &hub, &images, vision, true));
    let shell = wire_shell(api, &s, &baseline);
    let index = shell.tools.iter().position(|t| t.name == "read").unwrap();
    let read = baseline["tools"][index].clone();
    let mut mismatches = 0;
    let thinking = thinking_cases();
    for (options, allow) in wire_cases(api, read) {
        let projected = wire_control(api, vision, &shell, &options);
        for layer in 0..3 {
            *live.lock().unwrap() = wire_options(base.clone(), layer, &options);
            call(&hub, &conn, image_prompt(&s, "again", &[])).await;
            wait_idle(&s).await;
            assert!(last_text(&s) == "ok" && s.info().last_error.is_none());
            assert_eq!(m.count(), 1);
            let body = m.bodies.lock().unwrap().pop().unwrap();
            for key in [
                "tools",
                "tool_choice",
                "thinking",
                "max_tokens",
                "system",
                "instructions",
                "temperature",
                "parallel_tool_calls",
                "toolChoice",
                "function_call",
            ] {
                assert!(
                    body.get(key) == projected.get(key),
                    "shell projection mismatch"
                );
            }
            if api == Anthropic
                && let Some((_, _, expected, limit, choice)) =
                    thinking.iter().find(|(case, ..)| case == &options)
            {
                assert!(body.get("thinking") == Some(expected));
                assert!(body["max_tokens"].as_u64() == Some(*limit));
                assert!(body.get("tool_choice") == Some(choice));
            }
            if api == OpenAIChat {
                assert!(body["messages"][0] == projected["messages"][0]);
            }
            mismatches += usize::from(!wire_slots(&body, &hub, &images, vision, allow));
        }
    }
    assert_eq!(m.titles().len(), 1);
    assert_private(
        &m.titles()[0].to_string(),
        &private_needles(&hub, &images[1]),
    );
    mismatches
}

async fn large_original_read_boundary() {
    use rand::{RngCore, SeedableRng};

    const WIDTH: u32 = 2048;
    const HEIGHT: u32 = 1800;
    const READ_LIMIT: usize = 10 << 20;
    let mut pixels = vec![0; (WIDTH * HEIGHT * 3) as usize];
    rand::rngs::StdRng::seed_from_u64(17).fill_bytes(&mut pixels);
    let pixels = image::RgbImage::from_raw(WIDTH, HEIGHT, pixels).unwrap();
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(pixels)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    assert!(bytes.get_ref().len() > READ_LIMIT);
    let image = ImageData::new("image/png", STANDARD.encode(bytes.into_inner()));
    let native = Arc::new(std::sync::OnceLock::<String>::new());
    let arg = native.clone();
    let m = mock(Arc::new(move |n, _| match n {
        0 => Reply::Tools(vec![tool(
            "large",
            "read",
            json!({"path":arg.get().unwrap(), "purpose":"size boundary"}),
        )]),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "large-original");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let path = original_path(&hub, &image);
    assert!(native.set(path.to_string_lossy().into_owned()).is_ok());
    call(&hub, &hello_conn(&hub), image_prompt(&s, "large", &[image])).await;
    wait_idle(&s).await;
    let bodies = m.bodies();
    assert_eq!(bodies.len(), 2);
    assert!(bodies[0].to_string().contains("![image1](file:///"));
    let args = json!({"path":native.get().unwrap(), "purpose":"size boundary"});
    let replay = &non_system(&bodies[1])[1]["tool_calls"][0]["function"]["arguments"];
    let encoded = args.to_string();
    assert!(replay.as_str() == Some(encoded.as_str()));
    assert!(
        tool_results(&bodies[1])[0]["content"]
            .as_str()
            .unwrap()
            .contains("Image file too large:")
    );
}

#[tokio::test]
async fn attachment_paths_follow_wire_tools() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let mut mismatches = 0;
    for api in [OpenAIChat, OpenAIResponses, Anthropic] {
        for vision in [true, false] {
            mismatches += wire_matrix(api, vision).await;
        }
    }
    large_original_read_boundary().await;
    assert_eq!(mismatches, 0, "wire path decisions");
}

#[tokio::test]
async fn attachment_request_only() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    for vision in [true, false] {
        let m = mock(Arc::new(|n, _| match n {
            1 => Reply::Tools(vec![tool(
                "c",
                "context_window",
                json!({"purpose": "check"}),
            )]),
            _ => Reply::Text("ok".into()),
        }))
        .await;
        let mut cfg = if vision {
            vision_config(&m)
        } else {
            config(&m.url)
        };
        cfg.agents.get_mut(WORKER).unwrap().permission = perms(json!({"read": "ask"}));
        let (hub, work) = hub(cfg, "model-path");
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        let conn = hello_conn(&hub);
        prompt(&hub, &s, "plain");
        wait_idle(&s).await;
        let text = "[Image 8] uses [Image 3] then [Image 1] and [Image 3]";
        let a = tiny_png(12);
        let b = tiny_png(13);
        let images = [a.clone(), b, a];
        call(&hub, &conn, image_prompt(&s, text, &images)).await;
        wait_idle(&s).await;
        let bodies = m.bodies();
        assert_eq!(bodies.len(), 3);
        assert!(non_system(&bodies[0])[0]["content"] == "plain");
        assert!(bodies[0]["tools"] == bodies[1]["tools"]);
        assert!(bodies[0]["messages"][0] == bodies[1]["messages"][0]);
        let visuals = if vision { 3 } else { 0 };
        for body in &bodies[1..] {
            let json = body.to_string();
            assert_eq!(json.matches("file:///").count(), 3);
            assert_eq!(json.matches("base64,").count(), visuals);
            assert!(!json.contains("blob:v1:") && !json.contains("image omitted"));
            let history = non_system(body);
            let content = &history[2]["content"];
            let mut lines = content.as_str().unwrap_or_default().split("\n\n");
            if !vision {
                assert!(lines.next() == Some(text));
            }
            for (i, (ordinal, img)) in [1, 3, 8].into_iter().zip(&images).enumerate() {
                let path = dunce::canonicalize(original_path(&hub, img)).unwrap();
                let marker = if vision {
                    assert!(content[0]["text"] == text);
                    let url = format!("data:image/png;base64,{}", img.data);
                    assert!(content[i * 2 + 2]["image_url"]["url"] == url);
                    content[i * 2 + 1]["text"].as_str().unwrap()
                } else {
                    lines.next().unwrap()
                };
                let uri = marker
                    .strip_prefix(&format!("![image{ordinal}]("))
                    .unwrap()
                    .strip_suffix(')')
                    .unwrap();
                let parsed = reqwest::Url::parse(uri).unwrap();
                assert!(parsed.to_file_path().unwrap() == path);
            }
            assert!(vision || lines.next().is_none());
        }
        assert!(messages(&s)[2].raw_text() == text);
        let stored = serde_json::to_string(&s.persisted().messages).unwrap();
        assert!(!stored.contains("file:///"));

        // Replaying the same history after switching to Ask (even with a previous
        // Always grant), then disabling read, must never reuse a previous URI.
        call(
            &hub,
            &conn,
            Request::SetAgent {
                session_id: s.id.clone(),
                agent: WORKER.into(),
            },
        )
        .await;
        s.lock().always.insert("read".into());
        for policy in ["ask", "deny"] {
            if policy == "deny" {
                let mut st = s.lock();
                let cfg = Arc::make_mut(&mut st.cfg);
                cfg.agents.get_mut(WORKER).unwrap().permission = perms(json!({"read": "deny"}));
            }
            prompt(&hub, &s, policy);
            wait_idle(&s).await;
            let json = m.bodies().last().unwrap().to_string();
            assert!(!json.contains("file:///"));
            assert_eq!(json.matches("base64,").count(), visuals);
            assert_eq!(json.matches("image omitted").count(), 3 - visuals);
        }
        assert_eq!(m.count(), 5);
    }
}

#[tokio::test]
async fn mock_does_not_disclose_attachment_paths() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub_with(vision_config(&m), "no-path", |opts| opts.is_mock = true);
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let img = tiny_png(20);
    let req = image_prompt(&s, "look", std::slice::from_ref(&img));
    call(&hub, &hello_conn(&hub), req).await;
    wait_idle(&s).await;
    let json = m.bodies()[0].to_string();
    assert!(json.contains(&img.data) && !json.contains("file:///"));
}

#[tokio::test]
async fn attachment_cross_epoch() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("summary".into()))).await;
    let mut cfg = vision_config(&m);
    cfg.images_auto_resize = true;
    let (hub, work) = hub(cfg, "attachment-epoch");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);
    let img = tiny_png(21);
    let req = image_prompt(&s, "first", std::slice::from_ref(&img));
    let r = call(&hub, &conn, req).await;
    let mid = r["message_id"].as_str().unwrap();
    wait_idle(&s).await;
    check_original(&hub, &s, &img);
    ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual).unwrap();
    wait_idle(&s).await;
    prompt(&hub, &s, "after");
    wait_idle(&s).await;
    let bodies = m.bodies();
    assert_eq!(bodies.len(), 3);
    let fitted = ref_tools::imgfit::fit_image_data(&img).unwrap();
    for (i, body) in bodies.iter().enumerate() {
        let json = body.to_string();
        assert_eq!(json.contains("file:///"), i == 0);
        assert_eq!(json.contains(&fitted.data), i < 2);
        assert!(!json.contains(&img.data));
    }
    assert!(bodies[1].get("tools").is_none());
    ref_server::ops::close_session(&hub, &s).await;
    call(&hub, &conn, attach_request(&s, None)).await;
    let s = hub.session(&s.id).unwrap();
    assert!(s.lock().window_start_seq > 0);
    let get = get_attachment(&s, mid);
    assert!(call(&hub, &conn, get.clone()).await["image"] == json!(img));
    let undone = call(&hub, &conn, undo_request(&s, Some(mid.into()))).await;
    assert!(undone["images"] == json!([img]));
    assert!(messages(&s).is_empty());
    assert!(ref_server::api::handle(&hub, &conn, get).await.is_err());
}

// Compare the actual rows, not the tolerant loader's (possibly shorter) view.
type HistoryRow = (i64, String, i64, String, Option<String>);

fn history_db(hub: &Hub) -> rusqlite::Connection {
    assert!(hub.store.flush().is_ok());
    rusqlite::Connection::open(&hub.store.path).unwrap_or_else(|_| panic!("fixture database"))
}

fn history_rows(hub: &Hub, s: &Session) -> Vec<HistoryRow> {
    let db = history_db(hub);
    let mut query = db
        .prepare(
            "SELECT seq,id,time,data,layout_meta FROM messages WHERE session_id=?1 ORDER BY seq",
        )
        .unwrap_or_else(|_| panic!("history query"));
    let rows = query
        .query_map([&s.id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap_or_else(|_| panic!("history selection"));
    rows.collect::<Result<_, _>>()
        .unwrap_or_else(|_| panic!("history rows"))
}

fn damage_rows(hub: &Hub, s: &Session, seqs: &[i64]) {
    let db = history_db(hub);
    for seq in seqs {
        let changed = db.execute(
            "UPDATE messages SET data='{bad' WHERE session_id=?1 AND seq=?2",
            (&s.id, seq),
        );
        assert!(matches!(changed, Ok(1)));
    }
}

fn history_text(text: &str) -> ref_proto::Message {
    ref_server::session::user_message(MessageSource::Human, text.into(), vec![])
}

fn summary_row() -> ref_proto::Message {
    ref_server::session::user_message(MessageSource::Compaction, "summary".into(), vec![])
}

const HISTORY_WARNING: &str =
    "历史记录损坏或消息标识冲突，原记录已保留。模型只使用隔离点之后的上下文，较早文字可翻阅。";
const GAP_TEXT: &str = "此条历史已损坏，原记录已保留。";

#[tokio::test]
async fn undo_corrupt_prefix_is_read_only() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(vision_config(&m), "undo-prefix");
    let conn = hello_conn(&hub);
    for with_image in [false, true] {
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        s.lock().title_started = true;
        let img = tiny_png(31);
        let target = if with_image {
            let send = image_prompt(&s, "target", std::slice::from_ref(&img));
            call(&hub, &conn, send).await;
            wait_idle(&s).await;
            messages(&s)[0].clone()
        } else {
            history_text("target")
        };
        let mut history = vec![history_text("damaged")];
        if with_image {
            let mut earlier = target.clone();
            earlier.id = history_text("earlier").id;
            history.insert(0, earlier);
            history.push(history_text("survivor"));
        }
        let keep = history.len();
        history.extend([target, summary_row()]);
        s.lock().messages = history;
        ref_server::ops::close_session(&hub, &s).await;
        damage_rows(&hub, &s, &[i64::from(with_image)]);
        let rows = history_rows(&hub, &s);
        let snap = call(&hub, &conn, attach_request(&s, None)).await;
        assert!(snap["snapshot"]["start_seq"] == keep + 1);
        assert!(snap["snapshot"]["total_messages"] == keep + 2);
        let s = hub.session(&s.id).expect("reloaded");
        conn.out.drain();
        let undone = call(&hub, &conn, undo_request(&s, None)).await;
        assert!(undone["text"] == "target");
        assert!(history_rows(&hub, &s) == rows[..keep]);
        let events = events(&conn);
        let reset = events
            .iter()
            .position(|e| matches!(e, SessionEvent::Reset { .. }));
        let warning = events
            .iter()
            .position(|e| matches!(e, SessionEvent::Error { text } if text == HISTORY_WARNING));
        assert!(matches!((reset, warning), (Some(a), Some(b)) if a < b));
        assert!(s.lock().info.last_error.is_none());
        if with_image {
            assert!(undone["images"] == json!([img]));
            assert_eq!(s.lock().window_start_seq, 2);
            assert_eq!(messages(&s).len(), 1);
            assert!(messages(&s)[0].raw_text() == "survivor");
            let get = get_attachment(&s, &rows[0].1);
            assert!(call(&hub, &conn, get).await["image"] == json!(img));
        } else {
            assert_eq!(s.lock().window_start_seq, 1);
            assert!(messages(&s).is_empty());
            assert!(events.iter().any(|e| matches!(e, SessionEvent::Reset {
                messages, start_seq: 0, ..
            } if messages.len() == 1 && messages[0].id == "history-gap@0")));
        }
        ref_server::ops::close_session(&hub, &s).await;
        assert!(history_rows(&hub, &s) == rows[..keep]);
    }
}

fn history_page(s: &Session, before: Option<&str>, start_seq: Option<u64>, limit: u32) -> Request {
    Request::Messages {
        session_id: s.id.clone(),
        before: before.map(str::to_owned),
        start_seq,
        end_seq: None,
        limit: Some(limit),
    }
}

async fn check_gap_pages(hub: &Arc<Hub>, conn: &Arc<Conn>, s: &Session, first: &str) {
    let ids = [first, "history-gap@1", "history-gap@2"];
    for (i, id) in ids.iter().enumerate() {
        let seq = i as u64;
        let req = history_page(s, None, Some(seq), 1);
        let page = call(hub, conn, req).await;
        assert!(page["start_seq"] == seq && page["end_seq"] == seq + 1);
        assert!(page["more_before"] == (seq > 0));
        assert!(page["messages"][0]["id"] == *id);
        if i > 0 {
            let gap = &page["messages"][0];
            assert!(gap["source"]["kind"] == "reminder" && gap["role"] == "user");
            assert!(gap["parts"][0]["text"] == GAP_TEXT);
            assert!(gap["parts"].as_array().is_some_and(|p| p.len() == 1));
        }
        if let Some(next) = ids.get(i + 1) {
            let older = history_page(s, Some(next), None, 1);
            assert!(call(hub, conn, older).await == page);
        }
    }
    for invalid in ["history-gap@02", "history-gap@0", "history-gap@3"] {
        let req = history_page(s, Some(invalid), None, 1);
        assert!(ref_server::api::handle(hub, conn, req).await.is_err());
    }
}

#[tokio::test]
async fn history_barrier_survives_append_and_reopen() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let (m, hub, _, seed) =
        run_turn(Arc::new(|_, _| Reply::Text("ok".into())), "history-barrier").await;
    let earlier = history_text("hidden-before-gap");
    let first = earlier.id.clone();
    seed.lock().messages = vec![earlier, history_text("bad1"), history_text("bad2")];
    ref_server::ops::close_session(&hub, &seed).await;
    let intact = history_rows(&hub, &seed);
    damage_rows(&hub, &seed, &[1, 2]);
    let frozen = history_rows(&hub, &seed);
    for pass in 0..2 {
        let owner = hello_conn(&hub);
        let snap = call(&hub, &owner, attach_request(&seed, Some(1))).await;
        let s = hub.session(&seed.id).expect("live session");
        s.lock().title_started = true;
        assert_eq!(s.lock().window_start_seq, 3);
        assert!(
            owner
                .out
                .drain()
                .iter()
                .any(|f| matches!(f, ServerFrame::Toast {
            level: ref_proto::ToastLevel::Warn, text
        } if text == HISTORY_WARNING))
        );
        let watch = hello_conn(&hub);
        watch.lock().readonly = true;
        call(&hub, &watch, attach_request(&s, Some(1))).await;
        let frames = watch.out.drain();
        assert!(
            !frames
                .iter()
                .any(|f| matches!(f, ServerFrame::Toast { .. }))
        );
        assert!(frames.iter().any(|f| matches!(f, ServerFrame::Event {
            session_id, event: SessionEvent::Error { text }
        } if session_id == &s.id && text == HISTORY_WARNING)));
        check_gap_pages(&hub, &watch, &s, &first).await;
        let before = history_rows(&hub, &s);
        for id in [&first[..], "history-gap@2"] {
            let req = undo_request(&s, Some(id.into()));
            assert!(ref_server::api::handle(&hub, &owner, req).await.is_err());
        }
        assert!(
            !events(&owner)
                .iter()
                .any(|e| matches!(e, SessionEvent::Reset { .. }))
        );
        assert!(history_rows(&hub, &s) == before);
        if pass == 0 {
            assert!(messages(&s).is_empty());
            let snap = &snap["snapshot"];
            assert!(snap["total_messages"] == 3 && snap["start_seq"] == 2);
            assert!(snap["messages"][0]["id"] == "history-gap@2" && snap["more_before"] == true);
            prompt(&hub, &s, "after-gap");
            wait_idle(&s).await;
            let body = m.bodies()[0].to_string();
            assert!(body.contains("after-gap") && !body.contains("hidden-before-gap"));
            assert!(!body.contains(GAP_TEXT) && !body.contains(HISTORY_WARNING));
            let page = call(&hub, &owner, history_page(&s, None, Some(2), 2)).await;
            assert!(page["start_seq"] == 2 && page["end_seq"] == 4);
            assert!(page["messages"][0]["id"] == "history-gap@2");
            assert!(page["messages"][1]["id"] == messages(&s)[0].id);
        } else {
            assert!(before.len() == 5 && before[3].0 == 3);
            let req = undo_request(&s, Some(before[3].1.clone()));
            assert!(call(&hub, &owner, req).await["text"] == "after-gap");
            assert!(messages(&s).is_empty());
            assert_eq!(s.lock().window_start_seq, 3);
            assert!(history_rows(&hub, &s) == frozen);
            // The display anchor is only valid while that exact row is still bad.
            let restored = history_db(&hub).execute(
                "UPDATE messages SET data=?1 WHERE session_id=?2 AND seq=2",
                (&intact[2].3, &s.id),
            );
            assert!(matches!(restored, Ok(1)));
            let stale = history_page(&s, Some("history-gap@2"), None, 1);
            assert!(ref_server::api::handle(&hub, &owner, stale).await.is_err());
            damage_rows(&hub, &s, &[2]);
        }
        ref_server::ops::close_session(&hub, &s).await;
        assert!(history_rows(&hub, &s).starts_with(&frozen));
    }
}

#[tokio::test]
async fn undo_requires_an_intact_suffix_and_physical_sequence() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(vision_config(&m), "undo-invalid");
    for (i, mutation) in [
        "DELETE FROM messages WHERE session_id=?1 AND seq=0",
        "UPDATE messages SET data='{bad' WHERE session_id=?1 AND seq=1",
        "UPDATE messages SET data='{bad' WHERE session_id=?1 AND seq=2",
        "UPDATE messages SET id='changed' WHERE session_id=?1 AND seq=0",
        "UPDATE messages SET layout_meta=json_set(layout_meta,'$.seq',8) WHERE session_id=?1 AND seq=1",
    ]
    .into_iter()
    .enumerate()
    {
        let s = session(&hub, &work, &format!("invalid-{i}"), BUILD).await;
        let target = history_text("target");
        let mid = target.id.clone();
        let mut tail = history_text("tail");
        tail.role = Role::Assistant;
        s.lock().messages = vec![history_text("older"), target, tail, summary_row()];
        ref_server::ops::close_session(&hub, &s).await;
        let owner = attached_conn(&hub, &s).await;
        let s = hub.session(&s.id).expect("live session");
        assert!(matches!(history_db(&hub).execute(mutation, [&s.id]), Ok(1)));
        let rows = history_rows(&hub, &s);
        for id in [Some(mid), None] {
            let req = undo_request(&s, id);
            assert!(ref_server::api::handle(&hub, &owner, req).await.is_err());
            assert_eq!(s.lock().window_start_seq, 3);
            assert_eq!(messages(&s).len(), 1);
            assert!(history_rows(&hub, &s) == rows);
            assert!(!events(&owner).iter().any(|e| matches!(e, SessionEvent::Reset { .. })));
        }
    }
}

#[tokio::test]
async fn attach_rejects_a_false_compaction_or_reserved_id() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(vision_config(&m), "false-epoch");
    // Reject a false summary installation or a reserved ID gaining real authority.
    // A readable row with a consistently reserved ID still has a text projection.
    let reserved = "id='history-gap@1', data=json_set(data,'$.id','history-gap@1'),
                    layout_meta=json_set(layout_meta,'$.id','history-gap@1')";
    let images = [tiny_png(41), tiny_png(42)];
    assert!(images[0] != images[1]);
    for (name, with_images, change) in [
        (
            "false-summary",
            false,
            "layout_meta=json_set(layout_meta,'$.source_kind','compaction')",
        ),
        ("wrong-column", false, "id='different'"),
        ("reserved-id", false, reserved),
        ("legal-images", true, ""),
        ("reserved-images", true, reserved),
    ] {
        let s = session(&hub, &work, name, BUILD).await;
        let original = ["first", "second"]
            .into_iter()
            .zip(&images)
            .map(|(text, image)| {
                let slots = if with_images {
                    vec![image.clone()]
                } else {
                    vec![]
                };
                ref_server::session::user_message(MessageSource::Human, text.into(), slots)
            })
            .collect::<Vec<_>>();
        s.lock().messages = original.clone();
        let owner = hello_conn(&hub);
        close_live(&hub, &owner, &s).await;
        let intact = history_rows(&hub, &s);
        assert!(intact.len() == 2);
        for (i, msg) in original.iter().enumerate() {
            let (seq, id, time, data, layout) = &intact[i];
            assert!(*seq == i as i64 && *id == msg.id && *time == msg.time);
            assert!(serde_json::from_str::<Value>(data).is_ok_and(|v| v == json!(msg)));
            let meta = ref_proto::compute_layout_meta(i as u64, msg);
            assert!(layout.as_deref().is_some_and(|raw| {
                serde_json::from_str::<Value>(raw).is_ok_and(|v| v == json!(meta))
            }));
            if with_images {
                let get = get_attachment(&s, id);
                assert!(call(&hub, &owner, get).await["image"] == json!(images[i]));
            }
        }
        assert!(hub.session(&s.id).is_none());
        if change.is_empty() {
            let live_owner = hello_conn(&hub);
            call(&hub, &live_owner, attach_request(&s, None)).await;
            let live = hub.session(&s.id).expect("legal history");
            assert_eq!(live.lock().window_start_seq, 0);
            assert!(json!(messages(&live)) == json!(original));
            assert!(
                !checked_drain(&live_owner)
                    .iter()
                    .any(|f| matches!(f, ServerFrame::Toast { .. }))
            );
            let reply = call(&hub, &live_owner, undo_request(&live, None)).await;
            assert!(reply == json!({"text":"second", "images":[images[1]]}));
            let events = events(&live_owner);
            assert_eq!(
                events
                    .iter()
                    .filter(|e| matches!(e, SessionEvent::Reset { .. }))
                    .count(),
                1
            );
            assert!(history_rows(&hub, &live) == intact[..1]);
            close_live(&hub, &live_owner, &live).await;
            assert!(history_rows(&hub, &live) == intact[..1]);
            continue;
        }
        let sql = format!("UPDATE messages SET {change} WHERE session_id=?1 AND seq=1");
        assert!(matches!(history_db(&hub).execute(&sql, [&s.id]), Ok(1)));
        let rows = history_rows(&hub, &s);
        assert!(rows.len() == 2 && rows[0] == intact[0] && rows[1] != intact[1]);
        if change != reserved {
            let req = attach_request(&s, None);
            assert!(ref_server::api::handle(&hub, &owner, req).await.is_err());
            assert!(hub.session(&s.id).is_none());
            assert!(history_rows(&hub, &s) == rows);
            continue;
        }

        let mut second = original[1].clone();
        second.id = "history-gap@1".into();
        assert!(rows[1].0 == 1 && rows[1].1 == second.id && rows[1].2 == second.time);
        assert!(serde_json::from_str::<Value>(&rows[1].3).is_ok_and(|v| v == json!(second)));
        let meta = ref_proto::compute_layout_meta(1, &second);
        assert!(rows[1].4.as_deref().is_some_and(|raw| {
            serde_json::from_str::<Value>(raw).is_ok_and(|v| v == json!(meta))
        }));
        let mut anchor = second.clone();
        anchor.id = "history-dup@1".into();
        anchor.source = MessageSource::Reminder;
        let text = |value: &str| Part::Text {
            text: value.into(),
            time: second.time,
        };
        anchor.parts = vec![
            text("消息标识冲突，仅显示文字（原角色：用户，来源：人工输入）。"),
            second.parts[0].clone(),
        ];
        if with_images {
            anchor.parts.push(text("[图片已隔离]"));
        }
        for _ in 0..2 {
            let owner = hello_conn(&hub);
            let reply = call(&hub, &owner, attach_request(&s, None)).await;
            let snap = &reply["snapshot"];
            let live = hub.session(&s.id).expect("isolated history");
            assert_eq!(live.lock().window_start_seq, 2);
            assert!(messages(&live).is_empty());
            assert!(
                snap["total_messages"] == 2
                    && snap["start_seq"] == 1
                    && snap["more_before"] == true
            );
            assert!(snap["messages"] == json!([anchor]));
            let frames = checked_drain(&owner);
            let mut toasts = frames
                .iter()
                .filter(|f| matches!(f, ServerFrame::Toast { .. }));
            assert!(matches!(toasts.next(), Some(ServerFrame::Toast {
                level: ref_proto::ToastLevel::Warn, text
            }) if text == HISTORY_WARNING));
            assert!(toasts.next().is_none());
            let page = call(&hub, &owner, history_page(&s, None, Some(1), 1)).await;
            assert!(page["start_seq"] == 1 && page["end_seq"] == 2 && page["more_before"] == true);
            assert!(page["messages"] == snap["messages"]);
            let before = history_page(&s, Some(&anchor.id), None, 2);
            let older = call(&hub, &owner, before).await;
            assert!(
                older["start_seq"] == 0 && older["end_seq"] == 1 && older["more_before"] == false
            );
            assert!(older["messages"].as_array().is_some_and(|a| a.len() == 1));
            assert!(older["messages"][0]["id"] == original[0].id);
            for id in [second.id.as_str(), "history-gap@1@1", "history-dup@01"] {
                let req = history_page(&s, Some(id), None, 1);
                assert!(ref_server::api::handle(&hub, &owner, req).await.is_err());
            }
            if with_images {
                for id in [&second.id, &anchor.id] {
                    let get = get_attachment(&s, id);
                    let result = ref_server::api::handle(&hub, &owner, get).await;
                    assert!(matches!(result, Err(e) if e.code.is_none()
                        && e.message == "Image not found (the message may have been removed)."));
                }
                let get = get_attachment(&s, &original[0].id);
                assert!(call(&hub, &owner, get).await["image"] == json!(images[0]));
            }
            for id in [Some(second.id.clone()), Some(anchor.id.clone()), None] {
                let req = undo_request(&live, id);
                assert!(ref_server::api::handle(&hub, &owner, req).await.is_err());
            }
            assert_no_withdrawal(&owner);
            assert!(history_rows(&hub, &s) == rows);
            close_live(&hub, &owner, &live).await;
            assert!(history_rows(&hub, &s) == rows);
        }
    }
    assert!(m.count() == 0);
}

fn single_worker(test: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .expect("test runtime")
        .block_on(test);
}

#[test]
fn undo_rechecks_the_entire_disk_prefix() {
    single_worker(async {
        let _fixture = ATTACHMENT_FIXTURE.lock().await;
        for (tag, edit) in [("prefix-change", true), ("prefix-stable", false)] {
            let (_mock, hub, _, seed) =
                run_turn(Arc::new(|_, _| Reply::Text("ok".into())), tag).await;
            let history = vec![
                history_text("before"),
                history_text("target"),
                summary_row(),
            ];
            seed.lock().messages = history.clone();
            let conn = hello_conn(&hub);
            close_live(&hub, &conn, &seed).await;
            let conn = attached_conn(&hub, &seed).await;
            let s = hub.session(&seed.id).expect("live session");
            assert!(!Arc::ptr_eq(&s, &seed) && s.lock().window_start_seq == 2);
            assert!(json!(messages(&s)) == json!(&history[2..]));
            let rows = history_rows(&hub, &s);
            assert!(rows.len() == 3);
            for (i, msg) in history.iter().enumerate() {
                assert!(rows[i].0 == i as i64 && rows[i].1 == msg.id && rows[i].2 == msg.time);
                assert!(serde_json::from_str::<Value>(&rows[i].3).is_ok_and(|v| v == json!(msg)));
            }
            let req = undo_request(&s, None);
            let mut undo = std::pin::pin!(ref_server::api::handle(&hub, &conn, req));
            // W=2 and one resident summary: first clear its ID, then read the
            // strict prefix. Leave the same future suspended before consuming it.
            tokio::time::timeout(TIMEOUT, finish_read(undo.as_mut()))
                .await
                .expect("prefix check");
            tokio::time::timeout(TIMEOUT, finish_read(undo.as_mut()))
                .await
                .expect("first strict read");
            if edit {
                let mut expected = rows.clone();
                let mut edited = history[0].clone();
                let Part::Text { text, .. } = &mut edited.parts[0] else {
                    panic!("first text")
                };
                *text = "edited".into();
                expected[0].3 = serde_json::to_string(&edited).expect("edited row");
                assert!(expected[0].3 != rows[0].3 && expected[0].3.len() == rows[0].3.len());
                let updated = history_db(&hub).execute(
                    "UPDATE messages SET data=replace(data,?2,?3) WHERE session_id=?1 AND seq=0",
                    (&s.id, "\"before\"", "\"edited\""),
                );
                assert!(matches!(updated, Ok(1)));
                assert!(history_rows(&hub, &s) == expected);
                let result = tokio::time::timeout(TIMEOUT, undo)
                    .await
                    .expect("second strict read");
                assert!(matches!(result, Err(e) if e.code.is_none()
                    && e.message == "The conversation changed. Please retry undo."));
                assert_eq!(s.lock().window_start_seq, 2);
                assert!(json!(messages(&s)) == json!(&history[2..]));
                assert_no_withdrawal(&conn);
                assert!(history_rows(&hub, &s) == expected);
            } else {
                let result = tokio::time::timeout(TIMEOUT, undo)
                    .await
                    .expect("stable strict read");
                assert!(matches!(result, Ok(v) if v == json!({"text":"target", "images":[]})));
                assert_eq!(s.lock().window_start_seq, 0);
                assert!(json!(messages(&s)) == json!(&history[..1]));
                let events = events(&conn);
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| matches!(e, SessionEvent::Reset { .. }))
                        .count(),
                    1
                );
                assert!(history_rows(&hub, &s) == rows[..1]);
            }
            assert!(hub.session(&s.id).is_some_and(|now| Arc::ptr_eq(&now, &s)));
        }
    });
}

fn open_without_lease(cfg: ref_config::Config, root: &std::path::Path) -> Arc<Hub> {
    let Ok(lease) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join("data/.attachments.lock"))
    else {
        panic!("fixture lease");
    };
    assert!(lease.try_lock().is_ok());
    let hub = Hub::new(hub_options(cfg, root));
    // Wait for DB startup. Releasing the competing lease must NOT turn this
    // instance into a reference reader or writer partway through its lifetime.
    assert!(hub.store.flush().is_ok());
    drop(lease);
    hub
}

async fn close_live(hub: &Arc<Hub>, conn: &Arc<Conn>, s: &Session) {
    let close = Request::Close {
        session_id: s.id.clone(),
    };
    call(hub, conn, close).await;
    assert!(hub.session(&s.id).is_none());
}

async fn check_frozen_prompts(hub: &Arc<Hub>, s: &Arc<Session>, conn: &Arc<Conn>, old: &ImageData) {
    let live = messages(s);
    assert_eq!(s.lock().window_start_seq, 1);
    let inline = &live[1];
    let frozen = &live[3];
    assert!(inline.prompt_images()[0].image == *old);
    let slots = frozen.prompt_images();
    assert_eq!(slots.len(), 1);
    let slot = &slots[0];
    assert!(slot.image.mime == "image/png" && slot.image.data.is_empty());
    assert!(slot.image.id.is_none() && slot.image.size.is_none());
    assert!(slot.name.as_deref() == Some("fixture.png") && frozen.raw_text() == "frozen");
    let get = get_attachment(s, &inline.id);
    assert!(call(hub, conn, get).await["image"] == json!(old));
    let result = ref_server::api::handle(hub, conn, get_attachment(s, &frozen.id)).await;
    assert!(matches!(result, Err(e) if e.code.is_none()
        && e.message == "Attachment storage unavailable. Check the mount or restore a matching backup."));
    let rows = history_rows(hub, s);
    conn.out.drain();
    for req in [
        image_prompt(s, "new image", std::slice::from_ref(old)),
        undo_request(s, Some(inline.id.clone())),
        undo_request(s, Some(frozen.id.clone())),
        Request::Delete {
            session_id: s.id.clone(),
        },
    ] {
        let result = ref_server::api::handle(hub, conn, req).await;
        assert!(matches!(result, Err(e) if e.code.is_none()));
        assert!(hub.session(&s.id).is_some_and(|now| Arc::ptr_eq(s, &now)));
        assert!(history_rows(hub, s) == rows);
        assert_no_withdrawal(conn);
    }
}

async fn compact_history(hub: &Arc<Hub>, s: &Arc<Session>) {
    let run = ref_server::engine::start_custom_run(hub, s, ref_server::compaction::manual);
    assert!(run.is_ok());
    wait_idle(s).await;
}

#[tokio::test]
async fn text_only_preserves_frozen_rows_across_turns() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|n, _| match n {
        1 => Reply::Status(429, "retry".into()),
        2 => Reply::Tools(vec![tool("t", "context_window", json!({"purpose":"test"}))]),
        4 => Reply::Hang("partial".into()),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let mut cfg = vision_config(&m);
    cfg.images_auto_resize = false;
    let (shared, work) = hub(cfg.clone(), "unleased-history");
    let root = work.parent().expect("work root");
    let verify_rows = |rows: &[HistoryRow], expected: &[ref_proto::Message]| {
        assert!(rows.len() == expected.len());
        for (i, (seq, id, time, data, layout)) in rows.iter().enumerate() {
            let msg = &expected[i];
            assert!(*seq == i as i64 && *id == msg.id && *time == msg.time);
            assert!(serde_json::from_str::<Value>(data).is_ok_and(|v| v == json!(msg)));
            let meta = ref_proto::compute_layout_meta(i as u64, msg);
            assert!(layout.as_deref().is_some_and(|raw| {
                serde_json::from_str::<Value>(raw).is_ok_and(|v| v == json!(meta))
            }));
        }
    };

    // Ingest once. The donor's nameless prompt and finished answer stay in
    // their original order, with their original identities, in this depot.
    let donor = session(&shared, &work, "image-donor", BUILD).await;
    donor.lock().title_started = true;
    assert!(donor.lock().info.goal.is_none());
    let owner = hello_conn(&shared);
    let img = tiny_png(38);
    let old = tiny_png(39);
    let req = image_prompt(&donor, "frozen", std::slice::from_ref(&img));
    assert!(call(&shared, &owner, req).await["queued"] == false);
    wait_idle(&donor).await;
    assert!(m.count() == 1 && m.titles().is_empty());
    let source = messages(&donor);
    let [prompt, answer] = source.as_slice() else {
        panic!("donor history")
    };
    assert!(prompt.role == Role::User && prompt.source == MessageSource::Human);
    assert!(prompt.raw_text() == "frozen" && prompt.goal_context.is_none());
    let [Part::Text { .. }, Part::Image { image, name: None }] = prompt.parts.as_slice() else {
        panic!("donor image");
    };
    let bytes = STANDARD.decode(&img.data).expect("fixture PNG");
    let key = {
        use sha2::{Digest, Sha256};
        format!("blob:v1:{:x}", Sha256::digest(&bytes))
    };
    assert!(image.mime == img.mime && image.data.is_empty());
    assert!(image.id.as_ref() == Some(&key) && image.size == Some(bytes.len() as u64));
    assert!(answer.role == Role::Assistant && answer.time_end.is_some());
    assert!(answer.error.is_none() && answer.raw_text() == "ok");
    close_live(&shared, &owner, &donor).await;
    let donor_rows = history_rows(&shared, &donor);
    verify_rows(&donor_rows, &source);

    // Nothing in the target was saved before this single checked first write.
    let seed = session(&shared, &work, MAIN_SESSION, BUILD).await;
    assert!(seed.id != donor.id && history_rows(&shared, &seed).is_empty());
    let parents = history_db(&shared).query_row(
        "SELECT count(*) FROM sessions WHERE id=?1",
        [&seed.id],
        |r| r.get::<_, i64>(0),
    );
    assert!(matches!(parents, Ok(0)));
    let mut reference = ref_server::session::user_message(
        MessageSource::Human,
        prompt.raw_text(),
        vec![image.clone()],
    );
    let Part::Image { name, .. } = &mut reference.parts[1] else {
        panic!("seed image")
    };
    *name = Some("fixture.png".into());
    let inline =
        ref_server::session::user_message(MessageSource::Human, "inline".into(), vec![old.clone()]);
    // W=1, F=5. The last assistant is before F, but the trailing plain text
    // is writable. Neither a bad disk row nor the summary hides the reference.
    let mut assistant = answer.clone();
    assistant.id = ref_server::util::new_msg_id();
    let first = vec![
        history_text("bad"),
        summary_row(),
        inline,
        assistant,
        reference,
        history_text("tail"),
    ];
    let mut ids = std::collections::HashSet::new();
    assert!(
        source
            .iter()
            .chain(&first)
            .all(|msg| ids.insert(msg.id.as_str()))
    );
    {
        let mut st = seed.lock();
        assert!(
            shared
                .session(&seed.id)
                .is_some_and(|now| Arc::ptr_eq(&now, &seed))
        );
        assert!(!st.closed && st.info.goal.is_none() && st.run.is_none() && st.queue.is_empty());
        assert!(st.window_start_seq == 0 && st.messages.is_empty());
        st.title_started = true;
        st.messages = first.clone();
    }
    close_live(&shared, &owner, &seed).await;
    let intact = history_rows(&shared, &seed);
    verify_rows(&intact, &first);
    assert!(history_rows(&shared, &donor) == donor_rows);
    let get = get_attachment(&seed, &intact[4].1);
    assert!(call(&shared, &owner, get.clone()).await["image"] == json!(img));
    assert!(shared.session(&seed.id).is_none() && m.count() == 1);
    damage_rows(&shared, &seed, &[0]);
    let rows = history_rows(&shared, &seed);
    let mut damaged = intact;
    damaged[0].3 = "{bad".into();
    assert!(rows == damaged);
    let frozen = &rows[..5];
    assert!(shared.store.close().is_ok());
    drop(shared);

    let hub = open_without_lease(cfg.clone(), root);
    let conn = attached_conn(&hub, &seed).await;
    let s = hub.session(&seed.id).expect("degraded session");
    s.lock().title_started = true;
    assert!(
        messages(&s)
            .iter()
            .map(|v| &v.id)
            .eq(first[1..].iter().map(|v| &v.id))
    );
    check_frozen_prompts(&hub, &s, &conn, &old).await;
    for force in [false, true] {
        s.lock().force_persist = force;
        ref_server::ops::persist(&hub, &s);
        assert!(history_rows(&hub, &s) == rows);
    }
    compact_history(&hub, &s).await;
    assert_eq!(m.count(), 1);
    assert!(history_rows(&hub, &s) == rows);
    assert!(
        events(&conn)
            .iter()
            .any(|e| matches!(e, SessionEvent::Error { .. }))
    );
    let tail = call(&hub, &conn, undo_request(&s, None)).await;
    assert!(tail["text"] == "tail" && history_rows(&hub, &s) == frozen);
    let release = hold_queue(&hub, &s);
    let queued = call(&hub, &conn, image_prompt(&s, "withdraw", &[])).await;
    let remove = withdraw_request(&s, queued["message_id"].as_str().expect("queued id"));
    assert!(call(&hub, &conn, remove).await["text"] == "withdraw");
    assert!(release.send(()).is_ok());
    wait_idle(&s).await;
    assert!(history_rows(&hub, &s) == frozen);
    let switch = Request::SetAgent {
        session_id: s.id.clone(),
        agent: WORKER.into(),
    };
    call(&hub, &conn, switch).await;
    call(&hub, &conn, image_prompt(&s, "durable", &[])).await;
    wait_idle(&s).await;
    assert!(m.count() == 4 && last_text(&s) == "ok");
    let durable = history_rows(&hub, &s);
    assert!(durable.starts_with(frozen) && durable.len() > frozen.len());
    call(&hub, &conn, image_prompt(&s, "cancel", &[])).await;
    wait_session(&s, "partial", |s| last_text(s) == "partial").await;
    let cancel = call(&hub, &conn, undo_request(&s, None)).await;
    assert!(cancel["text"] == "cancel" && history_rows(&hub, &s) == durable);
    close_live(&hub, &conn, &s).await;
    call(&hub, &conn, attach_request(&s, None)).await;
    let s = hub.session(&seed.id).expect("reopened text tail");
    assert!(messages(&s).iter().any(|v| v.raw_text() == "durable"));
    assert!(history_rows(&hub, &s) == durable);
    compact_history(&hub, &s).await;
    assert_eq!(m.count(), 6);
    assert!(history_rows(&hub, &s).starts_with(&durable));
    assert!(
        messages(&s)
            .last()
            .is_some_and(|v| v.source == MessageSource::Compaction)
    );
    for body in &m.bodies()[1..] {
        let wire = body.to_string();
        // Both PNGs have the same header and trailer. Exclude only the known
        // legacy payload before testing the private reference's fragments.
        assert_private(&wire.replace(&old.data, ""), &private_needles(&hub, &img));
        assert!(wire.contains("[image unavailable]") && wire.contains(&old.data));
        assert_eq!(wire.matches("data:image/").count(), 1);
        assert!(!wire.contains("withdraw") && !wire.contains(GAP_TEXT));
    }
    close_live(&hub, &conn, &s).await;
    assert!(hub.store.close().is_ok());
    drop(hub);

    // Shared but with the depot inaccessible: preserve the real key, not an
    // empty projection. Restore the depot and verify the original bytes again.
    let depot = root.join("data/attachments");
    let saved = root.join("saved-depot");
    assert!(std::fs::rename(&depot, &saved).is_ok());
    assert!(std::fs::write(&depot, b"fixture").is_ok());
    let no_depot = Hub::new(hub_options(cfg.clone(), root));
    let Ok(history) = no_depot.store.load(&seed.id) else {
        panic!("shared load");
    };
    let original = history
        .messages
        .iter()
        .find(|v| v.id == rows[4].1)
        .expect("reference");
    assert!(json!(original) == json!(first[4]));
    assert!(original.prompt_images()[0].image == *image);
    assert!(no_depot.store.close().is_ok());
    drop(no_depot);
    assert!(std::fs::remove_file(&depot).is_ok());
    assert!(std::fs::rename(saved, depot).is_ok());
    let restored = Hub::new(hub_options(cfg, root));
    let owner = attached_conn(&restored, &seed).await;
    assert!(call(&restored, &owner, get).await["image"] == json!(img));
    assert!(history_rows(&restored, &seed).starts_with(&durable));
    assert!(history_rows(&restored, &donor) == donor_rows);
    assert!(restored.store.close().is_ok());
    assert!(std::fs::remove_dir_all(root).is_ok());
}

const SAVE_CONFLICT: &str = "保存冲突，本次更改仅在内存。请先复制未保存内容，勿关闭或更新。";

async fn check_copyable_draft(hub: &Arc<Hub>, s: &Arc<Session>, owner: &Arc<Conn>) {
    wait_until("conflict notification", TIMEOUT, || {
        events(owner)
            .iter()
            .any(|e| matches!(e, SessionEvent::Error { text } if text == SAVE_CONFLICT))
    })
    .await;
    assert!(hub.session(&s.id).is_some_and(|live| Arc::ptr_eq(&live, s)));
    assert!(!s.lock().closed);
    assert!(s.lock().info.closed_at.is_none());
    let fresh = hello_conn(hub);
    let response = call(hub, &fresh, attach_request(s, Some(1))).await;
    assert!(response["snapshot"]["messages"][0]["parts"][0]["text"] == "copy me");
    assert!(fresh.out.drain().iter().any(|frame| match frame {
        ServerFrame::Toast { text, .. } => text == SAVE_CONFLICT,
        ServerFrame::Event {
            event: SessionEvent::Error { text },
            ..
        } => text == SAVE_CONFLICT,
        _ => false,
    }));
    for req in [
        undo_request(s, None),
        Request::Close {
            session_id: s.id.clone(),
        },
        Request::Delete {
            session_id: s.id.clone(),
        },
    ] {
        assert!(ref_server::api::handle(hub, &fresh, req).await.is_err());
        assert!(hub.session(&s.id).is_some_and(|live| Arc::ptr_eq(&live, s)));
        assert!(
            messages(s)
                .last()
                .is_some_and(|v| v.raw_text() == "copy me")
        );
    }
}

#[tokio::test]
async fn text_only_conflicts_keep_the_live_draft_without_resurrecting_rows() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let cfg = vision_config(&m);
    let (shared, work) = hub(cfg.clone(), "text-conflicts");
    let root = work.parent().expect("work root");
    let owner = hello_conn(&shared);
    let bound = session(&shared, &work, "bound", BUILD).await;
    bound.lock().title_started = true;
    for n in [40, 41] {
        call(
            &shared,
            &owner,
            image_prompt(&bound, "same", &[tiny_png(n)]),
        )
        .await;
        wait_idle(&bound).await;
    }
    let mut swapped = messages(&bound)[0].clone();
    swapped.parts[1] = messages(&bound)[2].parts[1].clone();
    let swapped = serde_json::to_string(&swapped).unwrap_or_else(|_| panic!("fixture encoding"));
    close_live(&shared, &owner, &bound).await;
    let deleted = session(&shared, &work, "deleted", BUILD).await;
    let appended = session(&shared, &work, "appended", BUILD).await;
    for s in [&deleted, &appended] {
        s.lock().messages.push(history_text("baseline"));
        close_live(&shared, &owner, s).await;
    }
    assert!(shared.store.close().is_ok());
    drop(shared);

    let hub = open_without_lease(cfg, root);
    // With no frozen prefix a fresh text session must still save, close, and
    // release its original live instance (including any conflict watcher).
    let plain = session(&hub, &work, "plain", BUILD).await;
    plain.lock().title_started = true;
    let owner = attached_conn(&hub, &plain).await;
    call(&hub, &owner, image_prompt(&plain, "plain turn", &[])).await;
    wait_idle(&plain).await;
    let rows = history_rows(&hub, &plain);
    assert_eq!(rows.len(), 2);
    let reopen = attach_request(&plain, None);
    let weak = Arc::downgrade(&plain);
    close_live(&hub, &owner, &plain).await;
    drop(plain);
    wait_until("live instance released", TIMEOUT, || {
        weak.upgrade().is_none()
    })
    .await;
    let reply = call(&hub, &owner, reopen).await;
    assert!(reply["snapshot"]["messages"][0]["id"] == rows[0].1);
    assert!(reply["snapshot"]["messages"][1]["id"] == rows[1].1);

    for seed in [&bound, &deleted, &appended] {
        let conn = attached_conn(&hub, seed).await;
        let s = hub.session(&seed.id).expect("live draft");
        let db = history_db(&hub);
        if s.id == bound.id {
            let updated = db.execute(
                "UPDATE messages SET data=?1 WHERE session_id=?2 AND seq=0",
                (&swapped, &s.id),
            );
            assert!(matches!(updated, Ok(1)));
        } else if s.id == deleted.id {
            for sql in [
                "DELETE FROM messages WHERE session_id=?1",
                "DELETE FROM sessions WHERE id=?1",
            ] {
                assert!(matches!(db.execute(sql, [&s.id]), Ok(1)));
            }
        } else {
            // A second writer appended an ordinary row at the expected end.
            let added = db.execute(
                "INSERT INTO messages (session_id,seq,id,time,data,layout_meta)
                 SELECT session_id,1,'external',time,json_set(data,'$.id','external'),
                        json_set(layout_meta,'$.seq',1,'$.id','external')
                 FROM messages WHERE session_id=?1 AND seq=0",
                [&s.id],
            );
            assert!(matches!(added, Ok(1)));
        }
        drop(db);
        let external = history_rows(&hub, &s);
        s.lock().messages.push(history_text("copy me"));
        if s.id == appended.id {
            // F=0 still requires checking the last save before closing.
            let close = Request::Close {
                session_id: s.id.clone(),
            };
            assert!(ref_server::api::handle(&hub, &conn, close).await.is_err());
        } else {
            ref_server::ops::persist(&hub, &s);
        }
        check_copyable_draft(&hub, &s, &conn).await;
        ref_server::ops::persist(&hub, &s);
        assert!(history_rows(&hub, &s) == external);
        if s.id == deleted.id {
            assert!(!hub.store.exists(&s.id));
        }
    }
    hub.shutdown.cancel();
    assert!(hub.store.close().is_ok());
    assert!(std::fs::remove_dir_all(root).is_ok());
}

fn assert_no_withdrawal(conn: &Conn) {
    assert!(
        !events(conn)
            .iter()
            .any(|e| { matches!(e, SessionEvent::Reset { .. } | SessionEvent::Queue { .. }) })
    );
}

#[tokio::test]
async fn undo_stops_only_original_stream() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let before = gate.clone();
    let (m, hub, _, s) = run_turn(
        Arc::new(move |n, _| match n {
            0 => Reply::BeforeFirst(before.clone()),
            _ => Reply::Hang("partial".into()),
        }),
        "undo-stream",
    )
    .await;
    s.lock().title_started = true;
    let conn = attached_conn(&hub, &s).await;
    for n in 1..=2 {
        prompt(&hub, &s, "recover");
        wait_until("request sent", TIMEOUT, || m.count() == n).await;
        if n == 2 {
            wait_session(&s, "partial", |s| last_text(s) == "partial").await;
        }
        let live = messages(&s);
        assert_eq!(live.len(), 2);
        assert!(live[1].role == Role::Assistant);
        assert_eq!(live[1].raw_text().is_empty(), n == 1);
        let undone = call(&hub, &conn, undo_request(&s, None)).await;
        assert!(undone["text"] == "recover" && undone["images"] == json!([]));
        assert!(s.lock().run.is_none() && messages(&s).is_empty());
        let changes = events(&conn);
        assert_eq!(
            changes
                .iter()
                .filter(|e| matches!(e, SessionEvent::Reset { .. }))
                .count(),
            1
        );
        assert_eq!(m.count(), n);
    }
    gate.notify_one();
    // Neither a Human-sourced assistant nor a summary is an editable prompt.
    let mut assistant = history_text("not a draft");
    assistant.role = Role::Assistant;
    for row in [assistant, summary_row()] {
        let req = undo_request(&s, Some(row.id.clone()));
        s.lock().messages.push(row);
        assert!(call(&hub, &conn, req).await == json!({"text":"", "images":[]}));
        assert!(messages(&s).is_empty());
    }
}

#[tokio::test]
async fn unrestorable_undo_does_not_cancel_the_run() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(vision_config(&m), "undo-budget");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    s.lock().title_started = true;
    let conn = attached_conn(&hub, &s).await;
    let img = tiny_png(32);
    let send = image_prompt(&s, "missing", std::slice::from_ref(&img));
    call(&hub, &conn, send).await;
    wait_idle(&s).await;
    let path = original_path(&hub, &img);
    make_writable(&path);
    assert!(std::fs::remove_file(path).is_ok());
    let missing = messages(&s)[0].clone();
    // JSON escaping crosses 64 MiB without allocating a full frame. The old
    // inline image's name, like the text-only body, counts towards the limit.
    let large = || "\0".repeat(11 << 20);
    let mut legacy = history_text("");
    legacy.parts.push(Part::Image {
        image: tiny_png(33),
        name: Some(large()),
    });
    let release = hold_queue(&hub, &s);
    let cancel = s.lock().run.as_ref().expect("running").cancel.clone();
    conn.out.drain();
    for (target, code) in [
        (missing, Some("attachment_missing")),
        (history_text(&large()), None),
        (legacy, None),
    ] {
        let id = target.id.clone();
        s.lock().messages = vec![target];
        let req = undo_request(&s, None);
        let result = ref_server::api::handle(&hub, &conn, req).await;
        assert!(matches!(result, Err(e) if e.code == code && (code.is_some()
            || e.message == "Image limits exceeded. Try fewer or smaller images.")));
        assert!(!cancel.is_cancelled() && s.lock().messages[0].id == id);
        assert_no_withdrawal(&conn);
    }
    s.lock().messages.clear();
    assert!(release.send(()).is_ok());
    wait_idle(&s).await;
    assert_eq!(m.count(), 1);
}

fn withdraw_request(s: &Session, id: &str) -> Request {
    Request::RemoveQueued {
        session_id: s.id.clone(),
        message_id: id.into(),
    }
}

#[tokio::test]
async fn undo_never_discards_queue() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(vision_config(&m), "undo-queued");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    s.lock().title_started = true;
    let conn = attached_conn(&hub, &s).await;
    let img = tiny_png(34);
    let target = image_prompt(&s, "target", std::slice::from_ref(&img));
    call(&hub, &conn, target).await;
    wait_idle(&s).await;
    let run = ref_server::engine::start_custom_run(&hub, &s, |_, _, cancel| async move {
        cancel.cancelled().await;
    });
    assert!(run.is_ok());
    let queued = image_prompt(&s, "queued", std::slice::from_ref(&img));
    assert!(call(&hub, &conn, queued).await["queued"] == true);
    prompt(&hub, &s, "second");
    let queue = s.lock().queue.clone();
    assert_eq!(queue.len(), 2);
    let history = messages(&s);
    let cancel = s.lock().run.as_ref().expect("running").cancel.clone();
    let path = original_path(&hub, &img);
    make_writable(&path);
    assert!(std::fs::remove_file(path).is_ok());
    for busy in [true, false] {
        if !busy {
            // Model handoff rollback restoring the same queue to a now-idle run.
            s.lock().queue.clear();
            ref_server::engine::abort(&hub, &s, true);
            wait_idle(&s).await;
            s.lock().queue = queue.clone();
            ref_server::ops::persist(&hub, &s);
        }
        let rows = history_rows(&hub, &s);
        conn.out.drain();
        for mid in [None, Some(history[1].id.clone())] {
            let req = undo_request(&s, mid);
            let result = ref_server::api::handle(&hub, &conn, req).await;
            assert!(matches!(result, Err(e) if e.code.is_none()
                && e.message == "Process or remove queued messages before undo."));
            assert_eq!(s.lock().run.is_some(), busy);
            assert_eq!(cancel.is_cancelled(), !busy);
            assert!(json!(s.lock().queue) == json!(queue));
            assert!(json!(messages(&s)) == json!(history));
            assert!(history_rows(&hub, &s) == rows);
            assert_no_withdrawal(&conn);
        }
    }
    let remove = withdraw_request(&s, &queue[1].id);
    assert!(call(&hub, &conn, remove).await["text"] == "second");
    assert!(s.lock().queue[0].id == queue[0].id && m.count() == 1);
}

/// Hold the queue at a real run boundary without relying on a sleep.
fn hold_queue(hub: &Arc<Hub>, s: &Arc<Session>) -> tokio::sync::oneshot::Sender<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    ref_server::engine::start_custom_run(hub, s, |_, _, _| async move {
        let _ = rx.await;
    })
    .unwrap();
    tx
}

// In single_worker, enqueue the read behind a gate and wait for its completion
// without polling the continuation that decides whether to deliver the draft.
async fn finish_read<F: std::future::Future>(request: std::pin::Pin<&mut F>) {
    let (release, gate) = std::sync::mpsc::channel();
    let worker = tokio::task::spawn_blocking(move || gate.recv_timeout(TIMEOUT));
    assert!(futures_util::poll!(request).is_pending());
    assert!(release.send(()).is_ok());
    assert!(matches!(worker.await, Ok(Ok(()))));
    assert!(tokio::task::spawn_blocking(|| ()).await.is_ok());
}

#[test]
fn withdrawal_is_single_winner() {
    single_worker(async {
        use ref_server::api::handle;
        let _fixture = ATTACHMENT_FIXTURE.lock().await;
        let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
        let (hub, work) = hub(vision_config(&m), "withdrawal");
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        s.lock().title_started = true;
        let conn = attached_conn(&hub, &s).await;
        let img = tiny_png(35);
        for deliver in [false, true] {
            let release = hold_queue(&hub, &s);
            let req = image_prompt(&s, "withdraw", std::slice::from_ref(&img));
            assert!(call(&hub, &conn, req).await["queued"] == true);
            let original = s.lock().queue[0].clone();
            let remove = withdraw_request(&s, &original.id);
            conn.out.drain();
            let mut pending = std::pin::pin!(handle(&hub, &conn, remove.clone()));
            finish_read(pending.as_mut()).await;
            if !deliver {
                let won = call(&hub, &conn, remove.clone()).await;
                assert!(won == json!({"removed":true, "text":"withdraw", "images":[img]}));
            }
            assert!(release.send(()).is_ok());
            wait_idle(&s).await;
            assert!(matches!(pending.await, Ok(v) if v == json!({"removed":false})));
            assert!(call(&hub, &conn, remove).await == json!({"removed":false}));
            let frames = events(&conn);
            let queues = frames.iter().filter(
                |event| matches!(event, SessionEvent::Queue { messages } if messages.is_empty()),
            );
            assert_eq!(queues.count(), 1);
            assert!(
                !frames
                    .iter()
                    .any(|e| matches!(e, SessionEvent::Reset { .. }))
            );
            assert_eq!(
                messages(&s).iter().filter(|v| v.id == original.id).count(),
                usize::from(deliver)
            );
            assert_eq!(m.count(), usize::from(deliver));
        }
        assert!(m.bodies()[0].to_string().contains(&img.data));
    });
}

#[test]
fn restoration_rechecks_authority_and_exact_binding() {
    single_worker(async {
        use ref_server::api::handle;
        let _fixture = ATTACHMENT_FIXTURE.lock().await;
        let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
        let (hub, work) = hub(vision_config(&m), "withdraw-recheck");
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        s.lock().title_started = true;
        let owner = attached_conn(&hub, &s).await;
        let img = tiny_png(36);
        let req = image_prompt(&s, "before", std::slice::from_ref(&img));
        call(&hub, &owner, req).await;
        wait_idle(&s).await;
        let original = messages(&s)[0].clone();
        for queued in [false, true] {
            let mut draft = original.clone();
            let req = if queued {
                draft.id = history_text("queued").id;
                withdraw_request(&s, &draft.id)
            } else {
                undo_request(&s, None)
            };
            let replace = |row| {
                let mut st = s.lock();
                if queued {
                    st.queue = [row].into();
                } else {
                    st.messages[0] = row;
                }
            };
            replace(draft.clone());
            for index in [0, 1] {
                let mut pending = std::pin::pin!(handle(&hub, &owner, req.clone()));
                finish_read(pending.as_mut()).await;
                let mut changed = draft.clone();
                match &mut changed.parts[index] {
                    Part::Text { text, .. } => *text = "edited".into(),
                    Part::Image { name, .. } => *name = Some("edited".into()),
                    _ => panic!("draft fixture"),
                }
                replace(changed);
                let result = pending.await;
                if queued {
                    assert!(matches!(result, Ok(v) if v == json!({"removed":false})));
                } else {
                    assert!(matches!(result, Err(e) if e.code.is_none()));
                }
                assert_no_withdrawal(&owner);
                replace(draft.clone());
            }
            if queued {
                let rows = history_rows(&hub, &s);
                let history = messages(&s);
                let unique = s.lock().queue.clone();
                assert!(json!(unique) == json!([draft]));
                s.lock().queue.push_back(draft.clone());
                let both = s.lock().queue.clone();
                assert!(json!(both) == json!([draft, draft]));
                let result = handle(&hub, &owner, req).await;
                assert!(matches!(result, Err(e) if e.code.is_none()
                    && e.message == "Attachment storage unavailable. Check the mount or restore a matching backup."));
                assert!(json!(s.lock().queue) == json!(both));
                assert!(json!(messages(&s)) == json!(history));
                assert!(history_rows(&hub, &s) == rows);
                assert_no_withdrawal(&owner);
                assert!(json!(s.lock().queue.pop_back()) == json!(draft));
                assert!(json!(s.lock().queue) == json!(unique));
            }
        }
        let queue = s.lock().queue.clone();
        for missing in [false, true] {
            if missing {
                let path = original_path(&hub, &img);
                make_writable(&path);
                assert!(std::fs::remove_file(path).is_ok());
            }
            for kill in [false, true] {
                let client = hello_conn(&hub);
                let remove = withdraw_request(&s, &queue[0].id);
                let mut pending = std::pin::pin!(handle(&hub, &client, remove));
                finish_read(pending.as_mut()).await;
                s.lock().queue.clear();
                let mut undo = std::pin::pin!(handle(&hub, &client, undo_request(&s, None)));
                finish_read(undo.as_mut()).await;
                if kill {
                    client.kill.cancel();
                } else {
                    client.lock().readonly = true;
                }
                assert!(matches!(undo.await, Err(e) if e.code.is_none()));
                s.lock().queue = queue.clone();
                assert!(matches!(pending.await, Err(e) if e.code.is_none()));
                assert!(json!(s.lock().queue) == json!(queue));
                assert!(messages(&s)[0].id == original.id);
                assert_no_withdrawal(&owner);
            }
        }
    });
}

#[test]
fn undo_rejects_a_replaced_run_or_live_window() {
    single_worker(async {
        use ref_server::api::handle;
        let _fixture = ATTACHMENT_FIXTURE.lock().await;
        let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
        let (hub, work) = hub(vision_config(&m), "undo-recheck");
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        s.lock().title_started = true;
        let conn = attached_conn(&hub, &s).await;
        let req = image_prompt(&s, "original", &[tiny_png(37)]);
        call(&hub, &conn, req).await;
        wait_idle(&s).await;
        let original = messages(&s);
        let undo = || handle(&hub, &conn, undo_request(&s, Some(original[0].id.clone())));
        for running in [false, true] {
            let release = running.then(|| hold_queue(&hub, &s));
            let mut pending = std::pin::pin!(undo());
            finish_read(pending.as_mut()).await;
            if let Some(release) = release {
                assert!(release.send(()).is_ok());
                wait_idle(&s).await;
            }
            // An intervening run can start AND stop with all message IDs unchanged.
            assert!(hold_queue(&hub, &s).send(()).is_ok());
            wait_idle(&s).await;
            assert!(matches!(pending.await, Err(e) if e.code.is_none()));
            assert!(json!(messages(&s)) == json!(original));
            assert_no_withdrawal(&conn);
        }
        let mut changed = std::pin::pin!(undo());
        finish_read(changed.as_mut()).await;
        s.lock().window_start_seq = 1;
        assert!(changed.await.is_err());
        s.lock().window_start_seq = 0;
        let release = hold_queue(&hub, &s);
        let mut arrived = std::pin::pin!(undo());
        finish_read(arrived.as_mut()).await;
        prompt(&hub, &s, "arrived");
        assert!(arrived.await.is_err());
        assert!(
            !s.lock()
                .run
                .as_ref()
                .expect("original run")
                .cancel
                .is_cancelled()
        );
        assert!(release.send(()).is_ok());
        wait_idle(&s).await;
        assert!(m.count() == 2 && m.bodies()[1].to_string().contains("arrived"));
        let mut old = std::pin::pin!(undo());
        finish_read(old.as_mut()).await;
        ref_server::ops::close_session(&hub, &s).await;
        call(&hub, &conn, attach_request(&s, None)).await;
        let rows = history_rows(&hub, &s);
        assert!(old.await.is_err());
        assert!(history_rows(&hub, &s) == rows);
        let reopened = hub.session(&s.id).expect("reopened");
        assert!(messages(&reopened)[0].id == original[0].id);
    });
}

#[tokio::test]
async fn queued_attachment_restore_race() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(vision_config(&m), "attachment-race");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);
    let img = tiny_png(22);
    let release = hold_queue(&hub, &s);
    let req = image_prompt(&s, "queued", std::slice::from_ref(&img));
    let r = call(&hub, &conn, req).await;
    assert!(r["queued"] == true);
    let mid = r["message_id"].as_str().unwrap();
    let remove = Request::RemoveQueued {
        session_id: s.id.clone(),
        message_id: mid.into(),
    };
    let (withdrawn, _) = tokio::join!(call(&hub, &conn, remove.clone()), async {
        release.send(()).unwrap();
    });
    wait_idle(&s).await;
    let delivered = messages(&s).iter().filter(|msg| msg.id == mid).count();
    if withdrawn["removed"] == true {
        assert!(withdrawn["images"] == json!([img]));
        assert_eq!(delivered, 0);
    } else {
        assert_eq!(delivered, 1);
        assert!(m.bodies()[0].to_string().contains(&img.data));
    }
    let sent = m
        .bodies()
        .iter()
        .filter(|body| body.to_string().contains(&img.data))
        .count();
    assert_eq!(sent, delivered);
    assert!(call(&hub, &conn, remove).await["removed"] == false);
}

// Only ever used on generated fixtures inside this test's private data dir.
fn make_writable(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(windows)]
    {
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(false);
        std::fs::set_permissions(path, permissions).unwrap();
    }
}

#[tokio::test]
async fn missing_attachment_preserves_history_and_queue() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(vision_config(&m), "attachment-missing");
    let conn = hello_conn(&hub);
    let a = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let b = session(&hub, &work, "other", BUILD).await;
    let shared = tiny_png(24);
    let other = tiny_png(25);
    let legacy = tiny_png(26);
    let text = "preserve [Image 4] and [Image 2]";
    let send = image_prompt(&a, text, &[shared.clone(), other.clone()]);
    let r = call(&hub, &conn, send).await;
    let mid = r["message_id"].as_str().unwrap();
    wait_idle(&a).await;
    let release = hold_queue(&hub, &b);
    let send = image_prompt(&b, "queued", std::slice::from_ref(&shared));
    let queued = call(&hub, &conn, send).await;
    let qid = queued["message_id"].as_str().unwrap();
    let withdraw = Request::RemoveQueued {
        session_id: b.id.clone(),
        message_id: qid.into(),
    };
    let expected = json!({"image": shared, "resource": "original-v1"});
    for get in [get_attachment(&a, mid), get_attachment(&b, qid)] {
        assert!(call(&hub, &conn, get).await == expected);
    }
    let path = original_path(&hub, &shared);
    make_writable(&path);
    std::fs::remove_file(&path).unwrap();
    ref_server::ops::close_session(&hub, &a).await;
    call(&hub, &conn, attach_request(&a, None)).await;
    let a = hub.session(&a.id).unwrap();
    let retry = image_prompt(&a, "restore", std::slice::from_ref(&shared));
    let mut changed = STANDARD.decode(&shared.data).unwrap();
    *changed.last_mut().unwrap() ^= 1;
    for code in ["attachment_missing", "attachment_damaged"] {
        if code == "attachment_damaged" {
            let permissions = std::fs::metadata(&path).unwrap().permissions();
            make_writable(&path);
            std::fs::write(&path, &changed).unwrap();
            std::fs::set_permissions(&path, permissions).unwrap();
        }
        let before = messages(&a).len();
        for req in [
            get_attachment(&a, mid),
            get_attachment(&b, qid),
            undo_request(&a, Some(mid.into())),
            withdraw.clone(),
        ] {
            let result = ref_server::api::handle(&hub, &conn, req).await;
            assert!(matches!(result, Err(e) if e.code == Some(code)));
        }
        assert_eq!(messages(&a).len(), before);
        assert!(messages(&a)[0].raw_text() == text);
        assert!(b.lock().queue[0].id == qid);
        // A pre-upgrade inline image must survive independently of the depot.
        let old = ref_server::session::user_message(
            MessageSource::Human,
            "old".into(),
            vec![legacy.clone()],
        );
        let get_old = get_attachment(&a, &old.id);
        ref_server::engine::submit(&hub, &a, old);
        wait_idle(&a).await;
        assert!(call(&hub, &conn, get_old).await == json!({"image": legacy}));
        let json = m.bodies().last().unwrap().to_string();
        assert!(json.contains(text) && json.contains("[image unavailable]"));
        assert!(json.contains(&legacy.data) && json.contains(&other.data));
        assert!(!json.contains(&shared.data) && !json.contains(&STANDARD.encode(&changed)));
        assert_eq!(json.matches("file:///").count(), 1);
        assert!(json.contains("![image4](file:///"));
        if code == "attachment_missing" {
            call(&hub, &conn, retry.clone()).await;
            wait_idle(&a).await;
            for get in [get_attachment(&a, mid), get_attachment(&b, qid)] {
                assert!(call(&hub, &conn, get).await == expected);
            }
        } else {
            let failed = ref_server::api::handle(&hub, &conn, retry.clone()).await;
            assert!(failed.is_err());
            assert!(std::fs::read(&path).unwrap() == changed);
        }
    }
    let permissions = std::fs::metadata(&path).unwrap().permissions();
    make_writable(&path);
    std::fs::write(&path, STANDARD.decode(&shared.data).unwrap()).unwrap();
    std::fs::set_permissions(&path, permissions).unwrap();
    let restored = call(&hub, &conn, withdraw).await;
    assert!(restored["images"] == json!([shared]));
    assert!(restored.get("resource").is_none());
    release.send(()).unwrap();
    wait_idle(&b).await;
    let r = call(&hub, &conn, get_attachment(&a, mid)).await;
    assert!(r == expected);
}

const RATE_LIMIT: u16 = 429;
const TOO_LARGE: u16 = 413;
const JSON_OK: u16 = 200;
const PUBLIC_RATE: &str = "HTTP 429: model request failed";
const PUBLIC_FAILURE: &str = "Model request failed";
const PUBLIC_LIMIT: &str = "Model context limit exceeded";

#[derive(Clone, Default)]
struct PrivateLog(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for PrivateLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl PrivateLog {
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap()))
            .unwrap_or_else(|_| panic!("invalid trace encoding"))
    }
}

// A process-wide subscriber sees the spawned engine and blocking workers too.
// Never forward the child's stdout, stderr or trace (including on a panic).
async fn private_process(test: &str) -> Option<PrivateLog> {
    const CHILD: &str = "REF_PRIVATE_TEST";
    assert!(
        std::env::var_os("REF_DUMP_REQUESTS").is_none(),
        "dump enabled"
    );
    if std::env::var(CHILD).as_deref() != Ok(test) {
        let home = temp_dir("diagnostics");
        let mut cmd = tokio::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", test, "--test-threads=1"])
            .current_dir(&home)
            .env_clear()
            .env_remove("REF_DUMP_REQUESTS")
            .env(CHILD, test)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("TMPDIR", &home)
            .env("TEMP", &home)
            .env("TMP", &home)
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        if let Some(system) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", system);
        }
        let result = tokio::time::timeout(Duration::from_secs(120), cmd.output()).await;
        assert!(
            std::fs::remove_dir_all(home).is_ok(),
            "fixture cleanup failed"
        );
        let Ok(Ok(output)) = result else {
            panic!("isolated fixture failed")
        };
        let report = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            for id in ["private material", "private URI", "private reference"] {
                if report.contains(id) {
                    panic!("{id} in diagnostics");
                }
            }
            match test {
                "attachment_plain_option_diagnostics"
                    if report.contains("F2_OPTIONS_OVERPROTECTED") =>
                {
                    panic!("plain option diagnostics overprotected");
                }
                "attachment_summary_inherits_main_scope"
                    if report.contains("F2_SUMMARY_OVERPROTECTED") =>
                {
                    panic!("plain summary diagnostics overprotected");
                }
                _ => {}
            }
            panic!("isolated check failed");
        }
        assert!(report.contains("1 passed;"), "isolated check missing");
        return None;
    }

    let log = PrivateLog::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    assert!(tracing::subscriber::set_global_default(subscriber).is_ok());
    tokio::spawn(async {
        tracing::debug!("capture-debug");
        tracing::info!("capture-info");
        tracing::warn!("capture-warn");
    })
    .await
    .unwrap_or_else(|_| panic!("trace probe failed"));
    let captured = log.take();
    for probe in ["capture-debug", "capture-info", "capture-warn"] {
        assert!(captured.contains(probe), "trace probe missing");
    }
    Some(log)
}

async fn diagnostic_session(
    mut cfg: ref_config::Config,
    attempts: u32,
) -> (Arc<Hub>, Arc<Session>) {
    let root = std::env::current_dir()
        .unwrap()
        .join(ref_server::util::random_hex(8));
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    cfg.project_root = Some(dunce::canonicalize(&work).unwrap());
    let mut opts = hub_options(cfg, &root);
    opts.retry_limit = Some(attempts);
    let hub = Hub::new(opts);
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    (hub, s)
}

async fn notifications(hub: &Arc<Hub>) -> Arc<Conn> {
    let conn = hello_conn(hub);
    let req = Request::SetNotify {
        kinds: vec![NotifyKind::TurnError, NotifyKind::TurnDone],
    };
    call(hub, &conn, req).await;
    conn
}

const DIAG_PREFIX: &str = "diag-c62b-";
const DIAG_MAIN: &str = "diag-c62b-main";
const DIAG_RETRY: &str = "diag-c62b-retry";
const DIAG_END: &str = "diag-c62b-end";

struct F2Case<'a> {
    sid: &'a str,
    end: &'a str,
    retry: Option<&'a SessionStatus>,
    note: Option<&'a str>,
    needles: &'a [String],
}

enum F2History<'a> {
    Text,
    Window(&'a str),
    New(&'a str, &'a ImageData),
    Legacy(&'a str, &'a ImageData),
    Goal(&'a str, &'a ImageData),
    Tool(&'a str, usize, &'a ImageData),
}

impl F2History<'_> {
    // Message id, JSON pointer relative to that row, independent fixture bytes.
    fn slot(&self) -> Option<(&str, String, &ImageData)> {
        match *self {
            Self::Text | Self::Window(_) => None,
            Self::New(id, img) | Self::Legacy(id, img) => Some((id, "/parts/1".into(), img)),
            Self::Goal(id, img) => Some((id, "/goal_context/images/0".into(), img)),
            Self::Tool(id, i, img) => Some((id, format!("/parts/{i}/images/0"), img)),
        }
    }

    fn stub(&self, external: bool) -> ImageData {
        use sha2::{Digest, Sha256};

        let (id, _, img) = self.slot().expect("missing image fixture");
        let bytes = STANDARD.decode(&img.data).expect("invalid image fixture");
        let key = if external {
            match *self {
                Self::Goal(..) => ref_proto::goal_image_id(id, 0),
                Self::Tool(_, i, _) => ref_proto::image_id(id, i, 0),
                _ => ref_proto::image_id(id, 1, 0),
            }
        } else {
            format!("blob:v1:{:x}", Sha256::digest(&bytes))
        };
        ImageData {
            mime: img.mime.clone(),
            data: String::new(),
            id: Some(key),
            size: Some(bytes.len() as u64),
        }
    }
}

fn shot_done(part: &Part) -> bool {
    matches!(part, Part::Tool { name, call_id, state: ToolState::Done, .. }
        if name == "read" && call_id == "shot")
}

// Enumerate typed slots, but never reserialize the parsed rows for the privacy
// scan: unknown fields and siblings must survive in the original JSON copy.
fn image_slots_ok(rows: &mut Value, history: &F2History<'_>, external: bool) -> bool {
    let Some(rows) = rows.as_array_mut() else {
        return false;
    };
    let expected = history.slot();
    let mut seen = false;
    let mut ids = std::collections::HashSet::new();
    for row in rows {
        let Ok(msg) = serde_json::from_value::<ref_proto::Message>(row.clone()) else {
            return false;
        };
        if msg.id.is_empty() || row["source"] != json!(msg.source) || !ids.insert(msg.id.clone()) {
            return false;
        }
        let mut slots = Vec::new();
        if let Some(goal) = &msg.goal_context {
            for (n, img) in goal.images.iter().enumerate() {
                slots.push((format!("/goal_context/images/{n}"), img));
            }
        }
        for (i, part) in msg.parts.iter().enumerate() {
            match part {
                Part::Image { image, .. } => slots.push((format!("/parts/{i}"), image)),
                Part::Tool { images, .. } if !images.is_empty() => {
                    if !shot_done(part) {
                        return false;
                    }
                    for (n, img) in images.iter().enumerate() {
                        slots.push((format!("/parts/{i}/images/{n}"), img));
                    }
                }
                _ => {}
            }
        }
        for (path, img) in slots {
            let Some((id, want_path, original)) = &expected else {
                return false;
            };
            let role = if matches!(history, F2History::Tool(..)) {
                Role::Assistant
            } else {
                Role::User
            };
            if seen
                || msg.id != *id
                || msg.role != role
                || msg.source != MessageSource::Human
                || path != *want_path
            {
                return false;
            }
            seen = true;
            let new = matches!(history, F2History::New(..));
            if external || new {
                if img != &history.stub(external) {
                    return false;
                }
            } else if img != *original
                || row
                    .pointer(&path)
                    .is_none_or(|v| v.get("id").is_some() || v.get("size").is_some())
            {
                return false;
            }
            if !external {
                let leaf = if new { "id" } else { "data" };
                let Some(field) = row.pointer_mut(&format!("{path}/{leaf}")) else {
                    return false;
                };
                *field = Value::Null;
            }
        }
    }
    seen == expected.is_some()
}

fn internal_clean(mut value: Value, history: &F2History<'_>, needles: &[String]) -> bool {
    value
        .get_mut("messages")
        .is_some_and(|rows| image_slots_ok(rows, history, false))
        && private_violation(&value.to_string(), needles).is_none()
}

// Only optional control leaves may be inserted. The caller pins the row and
// part to the already verified fixture; never synthesize a missing container.
fn with_control_leaf(base: &Value, parent: &str, key: &str, replacement: Value) -> Option<Value> {
    let rows = base.get("messages")?.as_array()?;
    let mut copy = base.clone();
    let target = copy.pointer_mut(parent)?;
    match key {
        "error" if parent == "/messages/0" && rows.len() > 1 => {
            serde_json::from_value::<ref_proto::Message>(target.clone()).ok()?;
        }
        "name" | "meta" => {
            let (row, index) = parent.strip_prefix("/messages/")?.split_once("/parts/")?;
            let parts = rows
                .get(row.parse::<usize>().ok()?)?
                .get("parts")?
                .as_array()?;
            let index = index.parse::<usize>().ok()?;
            let part = serde_json::from_value::<Part>(parts.get(index)?.clone()).ok()?;
            match (key, &part) {
                ("name", Part::Image { .. }) if index == 1 => {}
                ("meta", Part::Tool { images, .. }) if shot_done(&part) && images.len() == 1 => {}
                _ => return None,
            }
        }
        _ => return None,
    }
    target.as_object_mut()?.insert(key.into(), replacement);
    Some(copy)
}

fn check_internal(value: &Value, history: &F2History<'_>, needles: &[String]) {
    let clean = |v| internal_clean(v, history, needles);
    assert!(
        clean(value.clone()),
        "private material or invalid image in internal history"
    );
    let rows = value["messages"].as_array().expect("missing rows");
    let prior_clean = |rows: &[Value]| rows.iter().rev().skip(1).all(|row| row["error"].is_null());
    assert!(prior_clean(rows), "nonterminal error");
    let Some((id, path, img)) = history.slot() else {
        return;
    };
    let i = rows
        .iter()
        .position(|m| m["id"] == id)
        .expect("missing image row");
    let reject = |path: &str, replacement: Value| {
        let mut bad = value.clone();
        *bad.pointer_mut(path).expect("missing control field") = replacement;
        assert!(!clean(bad), "internal history control");
    };
    let row = format!("/messages/{i}");
    let leaf = if matches!(history, F2History::New(..)) {
        "id"
    } else {
        "data"
    };
    let key = format!("{row}{path}/{leaf}");
    let material = value.pointer(&key).expect("missing control leaf").clone();
    let mut missing = value.clone();
    let slot = missing
        .pointer_mut(&format!("{row}{path}"))
        .unwrap()
        .as_object_mut()
        .unwrap();
    assert!(
        slot.remove(leaf).is_some() && !clean(missing),
        "missing image leaf"
    );
    let mut wrong = material.as_str().expect("missing image value").to_owned();
    let at = if leaf == "id" {
        "blob:v1:".len()
    } else {
        wrong.len() / 2
    };
    let digit = if wrong.as_bytes()[at] == b'0' {
        "1"
    } else {
        "0"
    };
    wrong.replace_range(at..=at, digit);
    reject(&key, json!(wrong));
    reject(&format!("{row}{path}/mime"), json!("image/jpeg"));
    if leaf == "id" {
        reject(&format!("{row}{path}/size"), json!(1));
    }
    reject(&format!("{row}/source"), json!(MessageSource::Compaction));
    let other = if rows[i]["role"] == "user" {
        Role::Assistant
    } else {
        Role::User
    };
    reject(&format!("{row}/role"), json!(other));
    if value.get("info").is_some() {
        reject("/info/last_error", material.clone());
    }
    reject(&format!("{row}/id"), json!("wrong-id"));
    reject("/messages/0/parts/0/text", material.clone());
    let mut copied = value.clone();
    copied["messages"][0]["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type":"image", "mime":img.mime, "data":"unrelated"
        }));
    assert!(!clean(copied), "extra image slot");

    let optional = |parent: &str, key: &str, leaks: &[Value]| {
        let path = format!("{parent}/{key}");
        let inject = |base: &Value, replacement: &Value| {
            let copy = with_control_leaf(base, parent, key, replacement.clone())
                .expect("invalid optional control parent");
            assert!(
                copy.pointer(&path) == Some(replacement),
                "optional control not written"
            );
            copy
        };
        let mut absent = value.clone();
        let object = absent.pointer_mut(parent).unwrap().as_object_mut().unwrap();
        object.remove(key);
        assert!(
            absent.pointer(&path).is_none(),
            "optional control still present"
        );
        let null = inject(value, &Value::Null);
        for base in [value, &absent, &null] {
            // internal_clean parses every Message while validating the slots.
            assert!(clean(base.clone()), "invalid optional control base");
            let harmless = inject(base, &json!("harmless"));
            if key == "error" {
                assert!(
                    !prior_clean(harmless["messages"].as_array().unwrap()),
                    "nonterminal error gate"
                );
            }
            assert!(clean(harmless), "harmless optional control");
            for leak in leaks {
                let bad = inject(base, leak);
                assert!(
                    image_slots_ok(&mut bad["messages"].clone(), history, false),
                    "broken control slots"
                );
                assert!(!clean(bad), "optional material accepted");
            }
        }
        assert!(with_control_leaf(value, "/missing", key, Value::Null).is_none());
        assert!(with_control_leaf(value, parent, "unexpected", Value::Null).is_none());
        let mut wrong = value.clone();
        for invalid in [Value::Null, json!({"type":"text", "text":"wrong parent"})] {
            *wrong.pointer_mut(parent).unwrap() = invalid;
            assert!(with_control_leaf(&wrong, parent, key, Value::Null).is_none());
        }
    };
    match history {
        F2History::New(..) | F2History::Legacy(..) => {
            optional(&format!("{row}{path}"), "name", &[material]);
            let mut moved = value.clone();
            moved["messages"][i]["parts"]
                .as_array_mut()
                .unwrap()
                .swap(0, 1);
            assert!(!clean(moved), "misplaced image");
        }
        F2History::Tool(_, index, _) => {
            optional(&format!("{row}/parts/{index}"), "meta", &[material]);
        }
        _ => {}
    }
    if rows.len() > 1 {
        let uri = needles
            .iter()
            .find(|n| n.starts_with("file:///"))
            .expect("missing URI control");
        optional(
            "/messages/0",
            "error",
            &[
                json!(uri),
                json!(uri.replace("file:///", "file%3A%2F%2F%2F")),
                json!(&img.data[..16]),
            ],
        );
    }
}

fn check_external_rows(rows: &Value, ids: &[String], history: &F2History<'_>) {
    let rows_match = |mut rows: Value| {
        rows.as_array().is_some_and(|rows| {
            rows.iter()
                .map(|m| m["id"].as_str())
                .eq(ids.iter().map(|id| Some(id.as_str())))
                && rows.iter().rev().skip(1).all(|row| row["error"].is_null())
        }) && image_slots_ok(&mut rows, history, true)
    };
    assert!(rows_match(rows.clone()), "external history");
    if let Some((id, path, img)) = history.slot() {
        let i = ids
            .iter()
            .position(|mid| mid == id)
            .expect("missing stub row");
        for (leaf, value) in [
            ("id", json!(history.stub(false).id)),
            ("data", json!(img.data)),
        ] {
            let mut bad = rows.clone();
            bad[i].pointer_mut(&path).expect("missing stub")[leaf] = value;
            assert!(!rows_match(bad), "external stub control");
        }
    }
}

fn check_event_images(evs: &[SessionEvent], history: &F2History<'_>) {
    let mut observed = false;
    for event in evs {
        match event {
            SessionEvent::Message { message } => {
                let target = history.slot().is_some_and(|(id, ..)| id == message.id);
                let complete =
                    !matches!(history, F2History::Tool(..)) || message.parts.iter().any(shot_done);
                let expected = if target && complete {
                    observed = true;
                    history
                } else {
                    &F2History::Text
                };
                assert!(
                    image_slots_ok(&mut json!([message]), expected, true),
                    "message image"
                );
            }
            SessionEvent::Part {
                message_id,
                index,
                part,
            } => match part {
                Part::Tool { images, .. } if shot_done(part) || !images.is_empty() => {
                    assert!(matches!(history, F2History::Tool(id, i, _)
                        if message_id == *id && index == i && shot_done(part)));
                    assert!(images.as_slice() == [history.stub(true)], "tool stub");
                    observed = true;
                }
                Part::Image { image, .. } => {
                    assert!(
                        matches!(history, F2History::New(id, _) | F2History::Legacy(id, _)
                        if message_id == *id && *index == 1 && *image == history.stub(true))
                    );
                }
                _ => {}
            },
            SessionEvent::Queue { messages } | SessionEvent::Reset { messages, .. } => {
                assert!(image_slots_ok(&mut json!(messages), &F2History::Text, true));
            }
            _ => {}
        }
    }
    assert!(observed == history.slot().is_some(), "missing stub event");
}

fn check_retry_history(rows: &[ref_proto::Message], history: &F2History<'_>, needles: &[String]) {
    let value = json!({"messages": rows});
    assert!(rows.iter().all(|m| m.error.is_none()) && diagnostic_free(&value));
    assert!(internal_clean(value, history, needles), "retry history");
}

// Only mask a verified leaf in a disposable copy. The original private-material
// checks still run on the unmodified output; logs never get an exception.
fn mask_diagnostic(value: &mut Value, path: &str, expected: &str) {
    let field = value.pointer_mut(path).expect("missing diagnostic field");
    assert!(
        field.as_str() == Some(expected),
        "unexpected diagnostic field"
    );
    if expected.contains(DIAG_PREFIX) {
        *field = Value::Null;
    }
}

fn diagnostic_free(value: &Value) -> bool {
    let text = value.to_string();
    !text.contains(DIAG_PREFIX)
        && !percent_encoding::percent_decode_str(&text)
            .decode_utf8_lossy()
            .contains(DIAG_PREFIX)
}

fn mask_last_assistant(messages: &mut Value, id: &str, expected: &str) {
    let last = messages
        .as_array_mut()
        .and_then(|rows| rows.last_mut())
        .expect("missing tail");
    assert!(
        last["role"] == "assistant" && last["id"] == id,
        "unexpected tail"
    );
    mask_diagnostic(last, "/error", expected);
}

fn mask_info(
    value: &mut Value,
    info: &ref_proto::SessionInfo,
    terminal: Option<&str>,
    retry: Option<&SessionStatus>,
) {
    if let Some(expected) = terminal
        && info.last_error.is_some()
    {
        mask_diagnostic(value, "/last_error", expected);
    }
    if let Some(SessionStatus::Retrying { error, .. }) = retry
        && Some(&info.status) == retry
    {
        mask_diagnostic(value, "/status/error", error);
    }
}

fn checked_drain(conn: &Conn) -> Vec<ServerFrame> {
    let frames = conn.out.drain();
    assert!(
        !conn.out.overflow.load(std::sync::atomic::Ordering::SeqCst),
        "frame overflow"
    );
    assert!(!conn.kill.is_cancelled(), "connection cancelled");
    frames
}

async fn until_list(
    conn: &Conn,
    sid: &str,
    status: &SessionStatus,
    last: Option<&str>,
) -> Vec<ServerFrame> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut frames = Vec::new();
        loop {
            let notified = conn.out.notify.notified();
            let start = frames.len();
            frames.extend(checked_drain(conn));
            if frames[start..].iter().any(|frame| {
                let ServerFrame::Sessions { sessions } = frame else {
                    return false;
                };
                let mut rows = sessions.iter().filter(|info| info.id == sid);
                rows.next().is_some_and(|info| {
                    &info.status == status && info.last_error.as_deref() == last
                }) && rows.next().is_none()
            }) {
                return frames;
            }
            tokio::select! {
                _ = notified => {}
                _ = conn.kill.cancelled() => panic!("connection cancelled"),
            }
        }
    })
    .await
    .expect("missing session broadcast")
}

#[derive(Clone, Copy, PartialEq)]
enum ReadRole {
    OldAttached,
    NotifyOnly,
    BeforeAttach,
    Reattached,
}

#[derive(Clone, Copy, PartialEq)]
enum F2Stream {
    RetryNotes,
    Notes,
    Attached,
    Readback(ReadRole),
}

fn frames_ok(frames: &[ServerFrame], stream: F2Stream, case: &F2Case<'_>) -> bool {
    use F2Stream::*;
    use ReadRole::*;

    if private_violation(&json!(frames).to_string(), case.needles).is_some() {
        return false;
    }
    // Only compare snapshots to previous snapshots from this same FIFO. A stale
    // sample may arrive after a newer synchronous event, even after TurnError.
    #[derive(Clone, Copy, PartialEq)]
    enum List {
        Initial,
        Retrying,
        ResumedCompact,
        ResumedBusy,
        FailedBusy,
        FailedIdle,
    }
    let readback = matches!(stream, Readback(_));
    let mut list = List::Initial;
    let mut retry_info = false;
    let mut compact_info = false;
    let mut busy_info = false;
    let mut closed = false;
    let mut history_seen = false;
    let mut terminal = false;
    let mut idle_info = false;
    let final_info = |info: &ref_proto::SessionInfo| {
        info.id == case.sid && info.status.is_idle() && info.last_error.as_deref() == Some(case.end)
    };
    for frame in frames {
        let mut value = json!(frame);
        match frame {
            ServerFrame::Event { session_id, event } => {
                if session_id != case.sid {
                    return false;
                }
                match (stream, event) {
                    (Readback(OldAttached), SessionEvent::Closed) if !closed => closed = true,
                    (Readback(OldAttached | Reattached), SessionEvent::Info { info })
                        if !closed && final_info(info) =>
                    {
                        idle_info = true;
                        mask_diagnostic(&mut value, "/event/info/last_error", case.end);
                    }
                    (Attached, event) => {
                        match event {
                            SessionEvent::Error { text } => {
                                if terminal || text != case.end {
                                    return false;
                                }
                                terminal = true;
                            }
                            SessionEvent::Info { info } => {
                                if info.id != case.sid
                                    || info.last_error.as_deref() != terminal.then_some(case.end)
                                {
                                    return false;
                                }
                                if matches!(info.status, SessionStatus::Retrying { .. }) {
                                    if terminal || Some(&info.status) != case.retry {
                                        return false;
                                    }
                                    retry_info = true;
                                } else if retry_info && !terminal {
                                    // Earlier (pre-retry) Info cannot authorize recovery.
                                    // Keep both witnesses as snapshots may arrive late.
                                    compact_info |= info.status == SessionStatus::Compacting;
                                    busy_info |= info.status == SessionStatus::Busy;
                                }
                                idle_info |= final_info(info);
                            }
                            _ => {}
                        }
                        // The entire inner event is checked in original order by both
                        // event_order_ok and diagnostic_events_clean in check_terminal.
                        if !diagnostic_free(&value["session_id"]) {
                            return false;
                        }
                        continue;
                    }
                    _ => return false,
                }
            }
            ServerFrame::Notify {
                session_id,
                notify_kind,
                detail,
                ..
            } => {
                if stream != Notes
                    || terminal
                    || *notify_kind != NotifyKind::TurnError
                    || session_id != case.sid
                    || detail.as_deref() != Some(case.end)
                {
                    return false;
                }
                terminal = true;
                mask_diagnostic(&mut value, "/detail", case.end);
            }
            ServerFrame::Sessions { sessions } => {
                let mut rows = sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, info)| info.id == case.sid);
                if let Some((i, info)) = rows.next() {
                    if rows.next().is_some() {
                        return false;
                    }
                    if readback {
                        if !final_info(info) {
                            return false;
                        }
                        mask_diagnostic(&mut value["sessions"][i], "/last_error", case.end);
                    } else if let Some(error) = info.last_error.as_deref() {
                        if !terminal || error != case.end {
                            return false;
                        }
                        list = match info.status {
                            SessionStatus::Busy if list != List::FailedIdle => List::FailedBusy,
                            SessionStatus::Idle if stream != Attached || idle_info => {
                                List::FailedIdle
                            }
                            _ => return false,
                        };
                    } else if matches!(list, List::FailedBusy | List::FailedIdle) {
                        return false;
                    } else if matches!(info.status, SessionStatus::Retrying { .. }) {
                        if Some(&info.status) != case.retry
                            || !matches!(list, List::Initial | List::Retrying)
                            || (stream == Attached && !retry_info)
                        {
                            return false;
                        }
                        list = List::Retrying;
                    } else if list != List::Initial {
                        list = match info.status {
                            SessionStatus::Compacting
                                if case.note.is_some()
                                    && matches!(list, List::Retrying | List::ResumedCompact)
                                    && (stream != Attached || compact_info) =>
                            {
                                List::ResumedCompact
                            }
                            SessionStatus::Busy if stream != Attached || busy_info => {
                                List::ResumedBusy
                            }
                            _ => return false,
                        };
                    }
                    if !readback {
                        mask_info(&mut value["sessions"][i], info, Some(case.end), case.retry);
                    }
                } else if !readback {
                    return false;
                }
            }
            ServerFrame::HistoryChanged { change, .. } if readback => {
                let Some(ref_proto::HistoryChange::Upserted { session }) = change else {
                    return false;
                };
                if history_seen
                    || stream == Readback(Reattached)
                    || closed
                    || !final_info(session)
                    || session.live
                    || session.attached != 0
                    || session.closed_at.is_none()
                {
                    return false;
                }
                history_seen = true;
                mask_diagnostic(&mut value, "/change/session/last_error", case.end);
            }
            _ => {}
        }
        if !diagnostic_free(&value) {
            return false;
        }
    }
    match stream {
        RetryNotes => list == List::Retrying,
        Notes | Attached => terminal && list == List::FailedIdle,
        Readback(OldAttached) => closed,
        Readback(Reattached) => idle_info,
        Readback(NotifyOnly | BeforeAttach) => true,
    }
}

async fn retry_notes(notes: &Conn, case: &F2Case<'_>) -> Vec<ServerFrame> {
    let status = case.retry.expect("missing retry fixture");
    let frames = until_list(notes, case.sid, status, None).await;
    assert!(
        frames_ok(&frames, F2Stream::RetryNotes, case),
        "invalid retry broadcast"
    );
    frames
}

fn check_retry_gate(info: &ref_proto::SessionInfo, case: &F2Case<'_>) {
    assert!(info.id == case.sid && info.last_error.is_none() && Some(&info.status) == case.retry);
    assert!(
        matches!(info.status, SessionStatus::Retrying { next_at, .. }
        if ref_proto::now_ms() < next_at),
        "expired retry gate"
    );
    let mut value = json!(info);
    assert_private(&value.to_string(), case.needles);
    mask_info(&mut value, info, None, case.retry);
    assert!(diagnostic_free(&value), "private material in retry info");
}

async fn terminal_frames(
    conn: &Conn,
    notes: &Conn,
    mut prefix: Vec<ServerFrame>,
    case: &F2Case<'_>,
) -> (Vec<ServerFrame>, Vec<ServerFrame>) {
    let idle = SessionStatus::Idle;
    let (mut attached, tail) = tokio::join!(
        until_list(conn, case.sid, &idle, Some(case.end)),
        until_list(notes, case.sid, &idle, Some(case.end)),
    );
    prefix.extend(tail);
    attached.extend(checked_drain(conn));
    prefix.extend(checked_drain(notes));
    (attached, prefix)
}

fn check_readback(conn: &Conn, role: ReadRole, case: &F2Case<'_>) {
    let frames = checked_drain(conn);
    assert!(
        frames_ok(&frames, F2Stream::Readback(role), case),
        "invalid readback frames"
    );
}

async fn reopen_f2(
    hub: &Arc<Hub>,
    s: &Session,
    conn: &Conn,
    notes: &Conn,
    case: &F2Case<'_>,
    history: &F2History<'_>,
) {
    check_reopen(hub, s, case.end, case.needles, Some(history)).await;
    // The batch publishes history and the final directory before Closed.
    check_readback(conn, ReadRole::OldAttached, case);
    check_readback(notes, ReadRole::NotifyOnly, case);
}

fn check_notes(conn: &Conn, expected: &[(NotifyKind, Option<&str>)], needles: &[String]) {
    check_session_notes(conn, expected, needles, None, None);
}

fn check_session_notes(
    conn: &Conn,
    expected: &[(NotifyKind, Option<&str>)],
    needles: &[String],
    session: Option<&str>,
    retry: Option<&SessionStatus>,
) {
    let frames = conn.out.drain();
    assert_private(&json!(frames).to_string(), needles);
    let terminal = match expected {
        [(NotifyKind::TurnError, Some(detail))] => Some(*detail),
        _ => None,
    };
    for frame in &frames {
        let mut value = json!(frame);
        match frame {
            ServerFrame::Notify {
                notify_kind: NotifyKind::TurnError,
                session_id,
                ..
            } => {
                if let Some(detail) = terminal {
                    assert!(session.is_none_or(|id| session_id == id));
                    mask_diagnostic(&mut value, "/detail", detail);
                }
            }
            // The notification connection also receives debounced session lists.
            ServerFrame::Sessions { sessions } => {
                for (i, info) in sessions.iter().enumerate() {
                    if session == Some(info.id.as_str()) {
                        mask_info(&mut value["sessions"][i], info, terminal, retry);
                    }
                }
            }
            _ => {}
        }
        assert!(
            diagnostic_free(&value),
            "private material in notification frames"
        );
    }
    let found = frames.iter().filter_map(|frame| match frame {
        ServerFrame::Notify {
            notify_kind,
            detail,
            ..
        } => Some((*notify_kind, detail.as_deref())),
        _ => None,
    });
    assert!(found.eq(expected.iter().copied()), "terminal notification");
}

fn check_failed(s: &Arc<Session>, expected: &str, needles: &[String]) -> Vec<ref_proto::Message> {
    let info = s.info();
    assert_private(&json!(info).to_string(), needles);
    assert!(info.last_error.as_deref() == Some(expected));
    let mut value = json!(info);
    mask_diagnostic(&mut value, "/last_error", expected);
    assert!(diagnostic_free(&value), "private material in info");
    let history = messages(s);
    let last = history.last().unwrap();
    assert!(last.role == Role::Assistant && last.error.as_deref() == Some(expected));
    assert_private(last.error.as_deref().unwrap(), needles);
    let mut rows = json!(history);
    mask_last_assistant(&mut rows, &last.id, expected);
    assert!(diagnostic_free(&rows), "private material in history");
    history
}

async fn check_reopen(
    hub: &Arc<Hub>,
    s: &Session,
    expected: &str,
    needles: &[String],
    f2: Option<&F2History<'_>>,
) {
    let (start, mut ids) = {
        let st = s.lock();
        (
            st.window_start_seq,
            st.messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        )
    };
    let id = ids.last().expect("missing assistant").clone();
    if let Some(history) = f2 {
        if let F2History::Window(prefix) = history {
            ids.insert(0, (*prefix).into());
            assert!(start == 1);
        } else {
            assert!(start == 0);
        }
    }
    let conn = hello_conn(hub);
    call(
        hub,
        &conn,
        Request::Close {
            session_id: s.id.clone(),
        },
    )
    .await;
    if f2.is_some() {
        assert!(hub.session(&s.id).is_none(), "session not unloaded");
    }
    let saved = hub
        .store
        .load(&s.id)
        .unwrap_or_else(|_| panic!("readback failed"));
    assert!(saved.info.last_error.as_deref() == Some(expected));
    assert!(saved.messages.last().unwrap().error.as_deref() == Some(expected));
    let mut stored = json!(saved);
    if let Some(history) = f2 {
        assert!(
            saved.info.id == s.id && saved.info.status.is_idle() && saved.window_start_seq == 0
        );
        assert!(
            saved.messages.iter().map(|m| &m.id).eq(&ids),
            "saved history range"
        );
        check_internal(&stored, history, needles);
    }
    mask_diagnostic(&mut stored, "/info/last_error", expected);
    mask_last_assistant(&mut stored["messages"], &id, expected);
    assert!(diagnostic_free(&stored), "private material in readback");
    let readback = f2.map(|_| F2Case {
        sid: &s.id,
        end: expected,
        retry: None,
        note: None,
        needles,
    });
    if let Some(case) = &readback {
        check_readback(&conn, ReadRole::BeforeAttach, case);
    }
    let mut snapshot = call(hub, &conn, attach_request(s, None)).await;
    assert_private(&snapshot.to_string(), needles);
    if let Some(history) = f2 {
        let snap = &snapshot["snapshot"];
        // These tiny histories have no nonzero compaction epoch after reloading.
        assert!(snap["info"]["id"] == s.id && snap["total_messages"] == ids.len());
        assert!(snap["info"]["status"] == json!(SessionStatus::Idle));
        assert!(snap["start_seq"] == 0 && snap["more_before"] == false);
        check_external_rows(&snap["messages"], &ids, history);
    }
    mask_diagnostic(&mut snapshot, "/snapshot/info/last_error", expected);
    mask_last_assistant(&mut snapshot["snapshot"]["messages"], &id, expected);
    assert!(diagnostic_free(&snapshot), "private material in snapshot");
    let req = Request::Messages {
        session_id: s.id.clone(),
        before: None,
        start_seq: Some(0),
        end_seq: Some(saved.messages.len() as u64),
        limit: None,
    };
    let mut page = call(hub, &conn, req).await;
    assert_private(&page.to_string(), needles);
    if let Some(history) = f2 {
        assert!(
            page["start_seq"] == 0 && page["end_seq"] == ids.len() && page["more_before"] == false
        );
        check_external_rows(&page["messages"], &ids, history);
    }
    mask_last_assistant(&mut page["messages"], &id, expected);
    assert!(diagnostic_free(&page), "private material in page");
    if let Some(case) = &readback {
        check_readback(&conn, ReadRole::Reattached, case);
    }
}

fn rate_limited(message: &str) -> Reply {
    Reply::StatusWithHeaders(
        RATE_LIMIT,
        vec![("retry-after".into(), "30".into())],
        json!({"error":{"message":message,"retry_after":60}}).to_string(),
    )
}

fn echoed_uri(body: &Value) -> String {
    let serialized = body.to_string();
    let (_, suffix) = serialized
        .split_once("![image1](")
        .expect("upstream marker");
    suffix.split_once(')').expect("closed marker").0.into()
}

#[derive(Clone, Copy)]
enum RetryEnd {
    Exhaust,
    Recover,
    Abort,
    ChangePermission,
}

async fn private_retry(end: RetryEnd, log: &PrivateLog) {
    let image = tiny_png(93);
    let data = image.data.clone();
    let m = mock(Arc::new(move |n, body| match (n, end) {
        (0, _) => {
            let uri = echoed_uri(body);
            rate_limited(&format!(
                "{uri} {ECHO_MARKER} too many tokens. Please try again in 90s"
            ))
        }
        (1, RetryEnd::Exhaust) => rate_limited(&data),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let (hub, s) = diagnostic_session(vision_config(&m), 2).await;
    let conn = attached_conn(&hub, &s).await;
    let watch = hello_conn(&hub);
    watch.lock().readonly = true;
    call(&hub, &watch, attach_request(&s, None)).await;
    assert!(watch.lock().watch.contains(&s.id));
    let notes = notifications(&hub).await;
    let needles = private_needles(&hub, &image);
    let began = ref_proto::now_ms();
    let request = image_prompt(&s, "retry", std::slice::from_ref(&image));
    let posted = call(&hub, &conn, request).await;
    wait_session(&s, "protected retry", |s| {
        matches!(s.info().status, SessionStatus::Retrying { .. })
    })
    .await;
    let first = &m.bodies()[0];
    let path = original_path(&hub, &image);
    let uri = reqwest::Url::parse(&echoed_uri(first)).unwrap();
    assert!(uri.to_file_path().unwrap() == dunce::canonicalize(&path).unwrap());
    assert!(first.to_string().contains(&image.data));
    let retry = s.info().status;
    assert!(
        matches!(retry, SessionStatus::Retrying { attempt: 1, next_at, .. }
        if next_at >= began + 30_000 && next_at <= ref_proto::now_ms() + 30_000)
    );
    check_notes(&notes, &[], &needles);
    match end {
        RetryEnd::Abort => ref_server::engine::abort(&hub, &s, true),
        RetryEnd::ChangePermission => {
            Arc::make_mut(&mut s.lock().cfg).permission = perms(json!({"read":"deny"}));
            assert!(ref_server::engine::retry_now(&s));
        }
        RetryEnd::Exhaust | RetryEnd::Recover => {
            make_writable(&path);
            std::fs::remove_file(path).unwrap();
            let req = Request::RetryNow {
                session_id: s.id.clone(),
            };
            assert!(call(&hub, &conn, req).await["retried"] == true);
        }
    }
    wait_idle(&s).await;
    let resent = matches!(end, RetryEnd::Exhaust | RetryEnd::Recover);
    assert_eq!(m.count(), 1 + usize::from(resent));
    if resent {
        let second = m.bodies()[1].to_string();
        assert!(second.contains("[image unavailable]"));
        assert_private(&second, &needles);
        let mid = posted["message_id"].as_str().unwrap();
        let missing = ref_server::api::handle(&hub, &conn, get_attachment(&s, mid)).await;
        assert!(matches!(missing, Err(e) if e.code == Some("attachment_missing")));
    }
    assert_private(&log.take(), &needles);
    assert!(matches!(retry, SessionStatus::Retrying { error, .. } if error == PUBLIC_RATE));
    let failure = match end {
        RetryEnd::Exhaust => Some(PUBLIC_RATE),
        RetryEnd::ChangePermission => Some("Session or model configuration changed; please retry."),
        _ => None,
    };
    for observer in [&conn, &watch] {
        let evs = events(observer);
        assert_private(&json!(evs).to_string(), &needles);
        assert!(evs.iter().any(|ev| matches!(
            ev,
            SessionEvent::Info { info } if matches!(
                &info.status, SessionStatus::Retrying { error, .. } if error == PUBLIC_RATE
            )
        )));
        let errors = evs.iter().filter_map(|ev| match ev {
            SessionEvent::Error { text } => Some(text.as_str()),
            _ => None,
        });
        assert!(errors.eq(failure));
    }
    if let Some(reason) = failure {
        check_failed(&s, reason, &needles);
        check_notes(&notes, &[(NotifyKind::TurnError, Some(reason))], &needles);
        if matches!(end, RetryEnd::Exhaust) {
            check_reopen(&hub, &s, reason, &needles, None).await;
            let reopened = hub.session(&s.id).unwrap();
            prompt(&hub, &reopened, "next");
            wait_idle(&reopened).await;
            assert!(reopened.info().last_error.is_none() && last_text(&reopened) == "ok");
            check_notes(&notes, &[(NotifyKind::TurnDone, None)], &needles);
        }
    } else {
        assert!(s.info().last_error.is_none());
        if matches!(end, RetryEnd::Recover) {
            assert!(last_text(&s) == "ok");
            check_notes(&notes, &[(NotifyKind::TurnDone, None)], &needles);
        } else {
            check_notes(&notes, &[], &needles);
        }
    }
}

async fn error_transports(log: &PrivateLog) {
    let image = tiny_png(94);
    let error = json!({"message":ECHO_MARKER,"type":"upstream_error"});
    let failed = json!({"type":"response.failed","response":{"error":error}});
    let anthropic = json!({"type":"error","error":error});
    let fragment = &image.data[image.data.len() - 16..];
    let encoded = format!(
        "{fragment} file%3A%2F%2F%2F{ECHO_MARKER}{}",
        "x".repeat(2500)
    );
    let partial = json!({"choices":[{"index":0,"delta":{"content":"partial"}}]});
    for (api, reply, expected) in [
        (OpenAIChat, Reply::Status(RATE_LIMIT, encoded), PUBLIC_RATE),
        (
            OpenAIChat,
            Reply::Status(JSON_OK, json!({"error":error}).to_string()),
            PUBLIC_FAILURE,
        ),
        (
            OpenAIChat,
            Reply::Status(JSON_OK, json!({"body":ECHO_MARKER}).to_string()),
            PUBLIC_FAILURE,
        ),
        (OpenAIChat, Reply::StreamError(error), PUBLIC_FAILURE),
        (
            OpenAIResponses,
            Reply::RawSse(format!("data: {failed}\n\n")),
            PUBLIC_FAILURE,
        ),
        (
            Anthropic,
            Reply::RawSse(format!("data: {anthropic}\n\n")),
            PUBLIC_FAILURE,
        ),
        (
            OpenAIChat,
            Reply::RawSse(format!("data: {partial}\n\n")),
            PUBLIC_FAILURE,
        ),
        (OpenAIChat, Reply::Disconnect, PUBLIC_FAILURE),
    ] {
        let m = mock(Arc::new(move |_, _| reply.clone())).await;
        let (hub, s) = diagnostic_session(api_config(&m, api, true), 1).await;
        let needles = private_needles(&hub, &image);
        let conn = attached_conn(&hub, &s).await;
        let request = image_prompt(&s, "format", std::slice::from_ref(&image));
        call(&hub, &conn, request).await;
        wait_idle(&s).await;
        assert_eq!(m.count(), 1);
        assert!(m.bodies()[0].to_string().contains(&image.data));
        assert_private(&log.take(), &needles);
        assert_private(&json!(events(&conn)).to_string(), &needles);
        check_failed(&s, expected, &needles);
    }

    // The invalid line must neither get logged nor hide the following delta.
    let m = mock(Arc::new(move |_, _| {
        let chunk = json!({"choices":[{"index":0,"delta":{"content":"ok"},
                                      "finish_reason":ECHO_MARKER}]});
        Reply::RawSse(format!(
            "data: {ECHO_MARKER}\ndata: {chunk}\n\ndata: [DONE]\n\n"
        ))
    }))
    .await;
    let (hub, s) = diagnostic_session(vision_config(&m), 1).await;
    let needles = private_needles(&hub, &image);
    let conn = attached_conn(&hub, &s).await;
    call(&hub, &conn, image_prompt(&s, "stream", &[image])).await;
    wait_idle(&s).await;
    let trace = log.take();
    assert!(trace.contains("skipping unparseable SSE data line"));
    assert_private(&trace, &needles);
    assert_private(&json!(events(&conn)).to_string(), &needles);
    assert!(s.info().last_error.is_none() && last_text(&s) == "ok");
    let last = messages(&s).pop().unwrap();
    assert!(last.error.as_deref() == Some("Response ended unexpectedly."));
}

async fn protected_sources(log: &PrivateLog) {
    for source in ["legacy", "stub", "goal", "summary", "opaque", "plain"] {
        let m = mock(Arc::new(|_, _| {
            Reply::Status(RATE_LIMIT, ECHO_MARKER.into())
        }))
        .await;
        let mut cfg = config(&m.url);
        if source == "opaque" {
            cfg.agents.get_mut(BUILD).unwrap().options.insert(
                "body".into(),
                json!({"messages":[{"role":"user","content":"opaque replacement"}]}),
            );
        }
        let (hub, s) = diagnostic_session(cfg, 1).await;
        let image = tiny_png(95);
        let needles = private_needles(&hub, &image);
        let (kind, images) = match source {
            "summary" => (MessageSource::Compaction, vec![]),
            "legacy" => (MessageSource::Human, vec![image.clone()]),
            "stub" => (MessageSource::Human, vec![ImageData::new("image/png", "")]),
            _ => (MessageSource::Human, vec![]),
        };
        let mut msg = ref_server::session::user_message(kind, "probe".into(), images);
        if source == "goal" {
            msg.goal_context = Some(ref_proto::GoalInjection {
                text: "goal".into(),
                images: vec![image],
            });
        }
        ref_server::engine::submit(&hub, &s, msg);
        wait_idle(&s).await;
        assert_eq!(m.count(), 1);
        let body = m.bodies()[0].to_string();
        assert!(!body.contains("file:///") && !body.contains("base64,"));
        match source {
            "legacy" | "goal" => assert!(body.contains("[image omitted:")),
            "stub" => assert!(body.contains("[image unavailable]")),
            "opaque" => assert!(body.contains("opaque replacement")),
            "plain" | "summary" => assert!(body.contains("probe")),
            _ => unreachable!(),
        }
        assert_private(&log.take(), &needles);
        if source == "plain" {
            assert!(s.info().last_error.unwrap().contains(ECHO_MARKER));
        } else {
            check_failed(&s, PUBLIC_RATE, &needles);
        }
    }
}

fn encrypted_include() -> Value {
    json!(["reasoning.encrypted_content"])
}

fn diagnostic_needles() -> Vec<String> {
    [DIAG_MAIN, DIAG_RETRY, DIAG_END].map(String::from).into()
}

fn check_f2_log(log: &PrivateLog, needles: &[String]) {
    let bytes = log.0.lock().unwrap().clone();
    let text = std::str::from_utf8(&bytes).unwrap_or_else(|_| panic!("invalid trace encoding"));
    let mut all = diagnostic_needles();
    all.push(DIAG_PREFIX.into());
    all.extend_from_slice(needles);
    all.sort_unstable();
    all.dedup();
    assert_private(text, &all);
}

fn diagnostic_retry() -> Reply {
    Reply::StatusWithHeaders(
        RATE_LIMIT,
        vec![("retry-after".into(), "30".into())],
        DIAG_RETRY.into(),
    )
}

async fn diagnostic_status(s: &Arc<Session>, began: i64) -> SessionStatus {
    wait_session(s, "diagnostic retry", |s| {
        matches!(s.info().status, SessionStatus::Retrying { .. })
    })
    .await;
    let status = s.info().status;
    assert!(
        matches!(status, SessionStatus::Retrying { attempt: 1, next_at, .. }
        if next_at >= began + 30_000 && next_at <= ref_proto::now_ms() + 30_000)
    );
    status
}

async fn retry_diagnostic(hub: &Arc<Hub>, s: &Arc<Session>, conn: &Arc<Conn>) {
    let req = Request::RetryNow {
        session_id: s.id.clone(),
    };
    assert!(call(hub, conn, req).await["retried"] == true);
    wait_idle(s).await;
}

fn event_order_ok(evs: &[SessionEvent], last_id: &str, case: &F2Case<'_>) -> bool {
    #[derive(Clone, Copy, PartialEq)]
    enum Step {
        Busy,
        Running,
        Open,
        Remove,
        Retry,
        Compact,
        Reset,
        Note,
        Done,
        Tail,
        Error,
        Idle,
    }
    use Step::*;

    let ordinary_retry = case.retry.is_some() && case.note.is_none();
    let mut steps = Vec::new();
    let mut status = None;
    let mut temporary = None;
    let mut first = None;
    let mut tail = false;
    let mut failed = false;
    for event in evs {
        match event {
            SessionEvent::Info { info } => {
                if info.id != case.sid || info.last_error.as_deref() != failed.then_some(case.end) {
                    return false;
                }
                let step = match &info.status {
                    SessionStatus::Idle if status.is_none() && !failed => continue,
                    SessionStatus::Idle if failed => Idle,
                    SessionStatus::Busy => Busy,
                    SessionStatus::Running if case.retry.is_none() => Running,
                    SessionStatus::Compacting if case.note.is_some() => Compact,
                    SessionStatus::Retrying { .. } if Some(&info.status) == case.retry => Retry,
                    _ => return false,
                };
                // A title update may repeat the current status around other events.
                // Validate the full value above before folding any such repetitions.
                if status != Some(step) {
                    steps.push(step);
                    status = Some(step);
                }
            }
            SessionEvent::Message { message } => {
                if tail {
                    return false;
                }
                if message.id == last_id {
                    if message.role != Role::Assistant || message.error.as_deref() != Some(case.end)
                    {
                        return false;
                    }
                    steps.push(Tail);
                    tail = true;
                } else if message.error.is_some() {
                    return false;
                } else if ordinary_retry && message.role == Role::Assistant {
                    let id = message.id.as_str();
                    if id.is_empty()
                        || !message.parts.is_empty()
                        || first == Some(id)
                        || temporary.is_some()
                    {
                        return false;
                    }
                    first.get_or_insert(id);
                    temporary = Some(id);
                    steps.push(Open);
                }
            }
            SessionEvent::Removed { message_id } if ordinary_retry => {
                if temporary.take() != Some(message_id.as_str()) {
                    return false;
                }
                steps.push(Remove);
            }
            SessionEvent::CompactionStream {
                reset, done, note, ..
            } => {
                if case.note.is_none() {
                    return false;
                }
                match (*reset, *done, note.as_deref()) {
                    (true, false, None) => steps.push(Reset),
                    (true, false, Some(text)) if Some(text) == case.note => steps.push(Note),
                    (false, true, None) => steps.push(Done),
                    (false, false, None) => {}
                    _ => return false,
                }
            }
            SessionEvent::Error { text } => {
                if !tail || failed || text != case.end {
                    return false;
                }
                steps.push(Error);
                failed = true;
            }
            _ => {}
        }
    }
    match (case.retry, case.note) {
        (None, None) => matches!(
            steps.as_slice(),
            [Busy, Tail, Error, Idle] | [Busy, Running, Busy, Tail, Error, Idle]
        ),
        (Some(_), None) => {
            steps
                == [
                    Busy, Open, Remove, Retry, Open, Busy, Remove, Tail, Error, Idle,
                ]
        }
        (Some(_), Some(_)) => {
            steps
                == [
                    Busy, Compact, Reset, Retry, Compact, Note, Done, Busy, Tail, Error, Idle,
                ]
        }
        (None, Some(_)) => false,
    }
}

fn diagnostic_events_clean(
    evs: &[SessionEvent],
    session: &str,
    last_id: &str,
    expected: &str,
    retry: Option<&SessionStatus>,
    note: Option<&str>,
) -> bool {
    let tail = evs
        .iter()
        .rposition(|ev| matches!(ev, SessionEvent::Message { .. }))
        .expect("missing terminal message");
    let mut terminal = None;
    for (i, event) in evs.iter().enumerate() {
        let mut value = json!(event);
        match event {
            SessionEvent::Message { message } if i == tail => {
                assert!(
                    message.role == Role::Assistant && message.id == last_id,
                    "unexpected assistant"
                );
                mask_diagnostic(&mut value, "/message/error", expected);
            }
            SessionEvent::Error { .. } => {
                mask_diagnostic(&mut value, "/text", expected);
                terminal = Some(expected);
            }
            SessionEvent::Info { info } if info.id == session => {
                mask_info(&mut value["info"], info, terminal, retry);
            }
            SessionEvent::CompactionStream {
                reset: true,
                done: false,
                note: Some(_),
                ..
            } => {
                if let Some(note) = note {
                    mask_diagnostic(&mut value, "/note", note);
                }
            }
            _ => {}
        }
        if !diagnostic_free(&value) {
            return false;
        }
    }
    true
}

fn check_diagnostic_field_controls() {
    let expected = format!("HTTP 429: {DIAG_END}");
    let mut last = history_text("tail");
    last.role = Role::Assistant;
    last.error = Some(expected.clone());
    let mut evs = vec![
        SessionEvent::Message {
            message: last.clone(),
        },
        SessionEvent::Error {
            text: expected.clone(),
        },
    ];
    let clean = |events: &[SessionEvent]| {
        diagnostic_events_clean(events, "session", &last.id, &expected, None, None)
    };
    assert!(clean(&evs), "diagnostic event control");
    evs.push(SessionEvent::Delta {
        message_id: last.id.clone(),
        index: 0,
        delta: ref_proto::Delta::Text {
            text: expected.clone(),
        },
    });
    assert!(!clean(&evs), "same-text delta accepted");
    evs.pop();
    let mut earlier = last.clone();
    earlier.id = "earlier".into();
    evs.insert(
        0,
        SessionEvent::Message {
            message: earlier.clone(),
        },
    );
    assert!(!clean(&evs), "earlier message event accepted");
    let mut rows = json!([earlier, last]);
    mask_last_assistant(&mut rows, &last.id, &expected);
    assert!(!diagnostic_free(&rows), "earlier message error accepted");
}

// These copies exercise the predicates, not the scheduler. Never enqueue them.
fn check_order_controls(
    evs: &[SessionEvent],
    notes: &[ServerFrame],
    last_id: &str,
    case: &F2Case<'_>,
) {
    let ordered = |events: &[SessionEvent]| event_order_ok(events, last_id, case);
    assert!(ordered(evs));
    let retry = evs
        .iter()
        .position(|ev| {
            matches!(ev, SessionEvent::Info { info }
        if Some(&info.status) == case.retry)
        })
        .expect("missing retry event");
    let resumed = evs
        .iter()
        .enumerate()
        .find_map(|(i, ev)| match ev {
            SessionEvent::Info { info } if i > retry && Some(&info.status) != case.retry => Some(i),
            _ => None,
        })
        .expect("missing recovery");
    let error = evs
        .iter()
        .position(|ev| matches!(ev, SessionEvent::Error { .. }))
        .unwrap();
    let tail = evs
        .iter()
        .position(|ev| {
            matches!(ev, SessionEvent::Message { message }
        if message.id == last_id)
        })
        .unwrap();
    let idle = evs
        .iter()
        .enumerate()
        .find_map(|(i, ev)| match ev {
            SessionEvent::Info { info } if i > error && info.status.is_idle() => Some(i),
            _ => None,
        })
        .expect("missing terminal info");
    for (at, allowed) in [(retry + 1, true), (resumed + 1, false), (evs.len(), false)] {
        let mut copy = evs.to_vec();
        copy.insert(at, evs[retry].clone());
        assert!(ordered(&copy) == allowed, "retry replay control");
    }
    for change_attempt in [true, false] {
        let mut copy = evs.to_vec();
        let SessionEvent::Info { info } = &mut copy[retry] else {
            unreachable!()
        };
        let SessionStatus::Retrying {
            attempt, next_at, ..
        } = &mut info.status
        else {
            unreachable!()
        };
        if change_attempt {
            *attempt += 1;
        } else {
            *next_at += 1;
        }
        assert!(!ordered(&copy), "retry identity control");
    }
    let mut early = evs.to_vec();
    let SessionEvent::Info { info } = &mut early[resumed] else {
        unreachable!()
    };
    info.last_error = Some(case.end.into());
    assert!(!ordered(&early), "early last error");
    let mut reversed = evs.to_vec();
    reversed.swap(tail, error);
    assert!(!ordered(&reversed), "reversed terminal events");
    assert!(!ordered(&evs[..idle]), "missing idle");

    let list = |i: usize| {
        let SessionEvent::Info { info } = &evs[i] else {
            unreachable!()
        };
        ServerFrame::Sessions {
            sessions: vec![info.clone()],
        }
    };
    let mut busy = list(idle);
    let ServerFrame::Sessions { sessions } = &mut busy else {
        unreachable!()
    };
    sessions[0].status = SessionStatus::Busy;
    let notify = notes
        .iter()
        .find(|f| matches!(f, ServerFrame::Notify { .. }))
        .unwrap();
    let n_ok = |frames: &[ServerFrame]| frames_ok(frames, F2Stream::Notes, case);
    let n = vec![notify.clone(), list(retry), list(idle)];
    assert!(n_ok(&n) && !n_ok(&n[..2]), "delayed notification list");
    assert!(n_ok(&[notify.clone(), busy.clone(), list(idle)]));
    let mut swapped = [notify.clone(), list(idle)];
    assert!(n_ok(&swapped));
    swapped.swap(0, 1);
    assert!(!n_ok(&swapped), "list before notification");
    let mut wrong = n.clone();
    let ServerFrame::Notify { session_id, .. } = &mut wrong[0] else {
        unreachable!()
    };
    session_id.push('x');
    assert!(!n_ok(&wrong), "wrong notification session");
    let mut leak = list(idle);
    let ServerFrame::Sessions { sessions } = &mut leak else {
        unreachable!()
    };
    sessions[0].title = DIAG_END.into();
    for extra in [
        list(retry),
        list(resumed),
        busy.clone(),
        notify.clone(),
        leak,
    ] {
        let mut copy = n.clone();
        copy.push(extra);
        assert!(!n_ok(&copy), "notification tail control");
    }
    let mut private_tail = n.clone();
    private_tail.push(ServerFrame::Toast {
        level: ref_proto::ToastLevel::Info,
        text: "ok".into(),
    });
    assert!(n_ok(&private_tail));
    let Some(ServerFrame::Toast { text, .. }) = private_tail.last_mut() else {
        unreachable!()
    };
    *text = "file:///".into();
    assert!(!n_ok(&private_tail), "private notification tail");
    let mut restored = n.clone();
    restored.insert(2, list(resumed));
    assert!(n_ok(&restored));
    restored.insert(3, list(retry));
    assert!(!n_ok(&restored), "retry after resumed list");

    let a_ok = |frames: &[ServerFrame]| frames_ok(frames, F2Stream::Attached, case);
    let mut a: Vec<_> = evs
        .iter()
        .map(|event| ServerFrame::Event {
            session_id: case.sid.into(),
            event: event.clone(),
        })
        .collect();
    a.extend([list(retry), list(idle)]);
    assert!(a_ok(&a), "delayed attached list");
    let mut copy = a.clone();
    copy.insert(error + 1, busy.clone());
    // A newer list sampled after Error excludes an older retry snapshot after it.
    assert!(!a_ok(&copy), "list regression");
    copy.remove(evs.len() + 1);
    assert!(a_ok(&copy), "busy with terminal error");
    copy.swap(error, error + 1);
    assert!(!a_ok(&copy), "list before error");
    let mut early_idle = a.clone();
    early_idle.remove(evs.len());
    assert!(a_ok(&early_idle));
    let final_list = early_idle.pop().unwrap();
    early_idle.insert(idle, final_list);
    assert!(!a_ok(&early_idle), "list before terminal idle");
    for (at, frame) in [
        (retry, list(retry)),
        (a.len(), list(retry)),
        (a.len(), a[retry].clone()),
        (a.len(), notify.clone()),
    ] {
        let mut copy = a.clone();
        copy.insert(at, frame);
        assert!(!a_ok(&copy), "attached order control");
    }

    // Replay the same late samples with and without the real notification
    // prefix. Only these copies stop at the first exact retry snapshot.
    let first = notes
        .iter()
        .position(|frame| {
            matches!(frame, ServerFrame::Sessions { sessions }
        if sessions.iter().any(|info| info.id == case.sid && info.last_error.is_none()
            && Some(&info.status) == case.retry))
        })
        .expect("missing retry prefix");
    let prefix = &notes[..=first];
    assert!(
        frames_ok(prefix, F2Stream::RetryNotes, case),
        "invalid retry prefix"
    );
    let prefixed = [prefix, n.as_slice()].concat();
    let resumed_busy = evs
        .iter()
        .enumerate()
        .find_map(|(i, event)| match event {
            SessionEvent::Info { info }
                if i > retry && info.status == SessionStatus::Busy && info.last_error.is_none() =>
            {
                Some(i)
            }
            _ => None,
        })
        .expect("missing busy recovery");
    let mut recoveries = vec![resumed_busy];
    if case.note.is_some() {
        recoveries.push(resumed);
    }
    for &at in &recoveries {
        let mut early = a.clone();
        let sample = early.remove(evs.len());
        early.insert(retry + 1, sample);
        early.insert(at + 2, list(at));
        assert!(a_ok(&early), "recovery after info");
        early.swap(at + 1, at + 2);
        assert!(!a_ok(&early), "recovery before info");
    }
    for (stream, base) in [
        (F2Stream::Notes, &n),
        (F2Stream::Notes, &prefixed),
        (F2Stream::Attached, &a),
    ] {
        // All synchronous events have already arrived, but the FIFO of
        // snapshots is still at Retrying. A debounce may skip any steps.
        let accepts = |extra: &[ServerFrame]| {
            let mut frames = base[..base.len() - 1].to_vec();
            frames.extend_from_slice(extra);
            frames.push(list(idle));
            frames_ok(&frames, stream, case)
        };
        assert!(
            accepts(&[]) && accepts(&[list(retry)]),
            "direct retry failure"
        );
        assert!(
            accepts(std::slice::from_ref(&busy)) && accepts(&[list(idle)]),
            "terminal samples"
        );
        assert!(
            !accepts(&[list(idle), busy.clone()]),
            "busy after idle failure"
        );
        for failed in [busy.clone(), list(idle)] {
            assert!(
                !accepts(&[failed, list(resumed_busy)]),
                "lost terminal error"
            );
        }
        for &at in &recoveries {
            assert!(accepts(&[list(at)]), "late recovery");
            assert!(accepts(&[list(at), list(at)]), "repeated recovery");
            assert!(
                accepts(&[list(at), list(resumed_busy), busy.clone()]),
                "busy failure"
            );
            assert!(!accepts(&[list(at), list(retry)]), "retry after recovery");
            let mut invalid = vec![
                SessionStatus::Idle,
                SessionStatus::Running,
                SessionStatus::WaitingPermission,
                SessionStatus::WaitingQuestion,
            ];
            if case.note.is_none() {
                invalid.push(SessionStatus::Compacting);
            }
            for status in invalid {
                let mut bad = list(at);
                let ServerFrame::Sessions { sessions } = &mut bad else {
                    unreachable!()
                };
                sessions[0].status = status;
                assert!(
                    !accepts(std::slice::from_ref(&bad)),
                    "invalid first recovery"
                );
                assert!(!accepts(&[list(at), bad]), "invalid later recovery");
            }
        }
        if case.note.is_some() {
            assert!(accepts(&[list(resumed), list(resumed_busy)]));
            assert!(
                !accepts(&[list(resumed_busy), list(resumed)]),
                "compacting after busy"
            );
        }
    }

    use ReadRole::*;
    use ref_proto::HistoryChange;
    let info = a[idle].clone();
    let closed = ServerFrame::Event {
        session_id: case.sid.into(),
        event: SessionEvent::Closed,
    };
    let SessionEvent::Info { info: final_info } = &evs[idle] else {
        unreachable!()
    };
    let mut session = final_info.clone();
    session.live = false;
    session.attached = 0;
    session.closed_at = Some(session.updated_at);
    let history = ServerFrame::HistoryChanged {
        change: Some(HistoryChange::Upserted { session }),
        total: None,
    };
    for role in [OldAttached, NotifyOnly, BeforeAttach, Reattached] {
        let readback = |frames: &[ServerFrame]| frames_ok(frames, F2Stream::Readback(role), case);
        let base = match role {
            OldAttached => vec![info.clone(), history.clone(), closed.clone()],
            NotifyOnly | BeforeAttach => vec![history.clone()],
            Reattached => vec![info.clone()],
        };
        assert!(readback(&base), "readback fixture");
        let appended = |frame: ServerFrame| {
            let mut copy = base.clone();
            copy.push(frame);
            readback(&copy)
        };
        match role {
            OldAttached => {
                assert!(readback(std::slice::from_ref(&closed)));
                assert!(
                    readback(&base[1..]) && !readback(&base[..2]),
                    "missing closed"
                );
                assert!(
                    !readback(&[closed.clone(), closed.clone()]),
                    "duplicate closed"
                );
                let mut moved = base.clone();
                moved.rotate_left(1);
                assert!(!readback(&moved), "info after closed");
                moved = base.clone();
                moved.swap(1, 2);
                assert!(!readback(&moved), "history after closed");
            }
            NotifyOnly | BeforeAttach => {
                assert!(readback(&[]));
                assert!(
                    !readback(std::slice::from_ref(&closed)),
                    "unsubscribed closed"
                );
                assert!(!readback(std::slice::from_ref(&info)), "unsubscribed info");
                assert!(!appended(info.clone()), "unsubscribed info");
            }
            Reattached => {
                assert!(readback(&[list(idle), info.clone()]) && appended(info.clone()));
                assert!(!readback(&[list(idle)]), "missing reattached info");
            }
        }
        assert!(!appended(closed.clone()), "unexpected closed");
        assert!(!appended(history.clone()), "unexpected history");
        assert!(
            !appended(notify.clone()) && !appended(list(retry)),
            "readback retry or notify"
        );
        let mut interleaved = base.clone();
        interleaved.insert(0, list(idle));
        interleaved.insert(1, ServerFrame::Sessions { sessions: vec![] });
        interleaved.push(list(idle));
        assert!(readback(&interleaved), "late readback lists");
        let mut duplicate = list(idle);
        let ServerFrame::Sessions { sessions } = &mut duplicate else {
            unreachable!()
        };
        sessions.push(final_info.clone());
        assert!(!appended(duplicate), "duplicate target session");
        let toast = |text: &str| ServerFrame::Toast {
            level: ref_proto::ToastLevel::Info,
            text: text.into(),
        };
        assert!(
            appended(toast("ok")) && !appended(toast("file:///")),
            "readback private tail"
        );

        // Perturb a single authorized frame, not a batch already missing a
        // required event. A wrong inner list id alone means an absent sid.
        for (i, frame) in interleaved.iter().enumerate() {
            let reject = |bad: ServerFrame| {
                let mut frames = interleaved.clone();
                frames[i] = bad;
                assert!(!readback(&frames), "invalid readback frame");
            };
            if let ServerFrame::Event { event, .. } = frame {
                reject(ServerFrame::Event {
                    session_id: format!("{}x", case.sid),
                    event: event.clone(),
                });
                if matches!(event, SessionEvent::Closed) {
                    continue;
                }
            }
            if let ServerFrame::HistoryChanged { change, .. } = frame {
                for other in [None, Some(HistoryChange::Reload)] {
                    reject(ServerFrame::HistoryChanged {
                        change: other,
                        total: None,
                    });
                }
                let Some(HistoryChange::Upserted { session }) = change else {
                    unreachable!()
                };
                for bad in [
                    ref_proto::SessionInfo {
                        live: true,
                        ..session.clone()
                    },
                    ref_proto::SessionInfo {
                        attached: 1,
                        ..session.clone()
                    },
                    ref_proto::SessionInfo {
                        closed_at: None,
                        ..session.clone()
                    },
                ] {
                    reject(ServerFrame::HistoryChanged {
                        change: Some(HistoryChange::Upserted { session: bad }),
                        total: None,
                    });
                }
            }
            if matches!(frame, ServerFrame::Sessions { sessions } if sessions.is_empty()) {
                continue;
            }
            let modified = |change: &dyn Fn(&mut ref_proto::SessionInfo)| {
                let mut bad = frame.clone();
                let target = match &mut bad {
                    ServerFrame::Event {
                        event: SessionEvent::Info { info },
                        ..
                    } => info,
                    ServerFrame::HistoryChanged {
                        change: Some(HistoryChange::Upserted { session }),
                        ..
                    } => session,
                    ServerFrame::Sessions { sessions } => &mut sessions[0],
                    _ => unreachable!(),
                };
                change(target);
                bad
            };
            if !matches!(frame, ServerFrame::Sessions { .. }) {
                reject(modified(&|info| info.id.push('x')));
            }
            reject(modified(&|info| info.status = SessionStatus::Busy));
            reject(modified(&|info| info.last_error = None));
            reject(modified(&|info| info.last_error = Some("wrong".into())));
            reject(modified(&|info| info.title = DIAG_END.into()));
            let mut same = interleaved.clone();
            same[i] = modified(&|info| info.title = case.end.into());
            assert!(
                readback(&same) != case.end.contains(DIAG_PREFIX),
                "same-text title"
            );
        }
    }
}

fn check_terminal(
    s: &Arc<Session>,
    attached: &[ServerFrame],
    notes: &[ServerFrame],
    case: &F2Case<'_>,
    history: &F2History<'_>,
) -> Vec<SessionEvent> {
    let F2Case {
        sid,
        end: expected,
        needles,
        retry,
        note,
    } = *case;
    assert!(sid == s.id && s.info().id == sid);
    assert!(
        frames_ok(attached, F2Stream::Attached, case),
        "invalid attached frames"
    );
    assert!(
        frames_ok(notes, F2Stream::Notes, case),
        "invalid notification frames"
    );
    let evs: Vec<_> = attached
        .iter()
        .filter_map(|frame| match frame {
            ServerFrame::Event { event, .. } => Some(event.clone()),
            _ => None,
        })
        .collect();
    check_event_images(&evs, history);
    assert_private(&json!(evs).to_string(), needles);
    let errors = evs.iter().filter_map(|event| match event {
        SessionEvent::Error { text } => Some(text.as_str()),
        _ => None,
    });
    assert!(errors.eq([expected]));
    assert!(
        evs.iter()
            .any(|event| matches!(event, SessionEvent::Info { info }
        if info.status.is_idle() && info.last_error.as_deref() == Some(expected)))
    );
    let rows = check_failed(s, expected, needles);
    check_internal(&json!({"messages": rows}), history, needles);
    let last_id = &rows.last().expect("missing assistant").id;
    assert!(
        event_order_ok(&evs, last_id, case),
        "invalid terminal order"
    );
    assert!(
        diagnostic_events_clean(&evs, sid, last_id, expected, retry, note),
        "private material in events"
    );
    assert!(s.info().status.is_idle());
    if case.retry.is_some() {
        check_order_controls(&evs, notes, last_id, case);
    }
    evs
}

async fn option_diagnostic(
    log: &PrivateLog,
    api: ApiKind,
    options: Value,
    reasoning: bool,
    temperature: Option<f64>,
    protected: bool,
) -> bool {
    let m = mock(Arc::new(|_, _| Reply::Status(RATE_LIMIT, DIAG_END.into()))).await;
    let mut cfg = api_config(&m, api, false);
    let model = cfg
        .providers
        .get_mut("mock")
        .unwrap()
        .models
        .get_mut("m")
        .unwrap();
    model.reasoning = reasoning;
    model.temperature = temperature;
    cfg.agents.get_mut(BUILD).unwrap().options = options.as_object().unwrap().clone();
    let (hub, s) = diagnostic_session(cfg, 1).await;
    let conn = attached_conn(&hub, &s).await;
    let notes = notifications(&hub).await;
    prompt(&hub, &s, "plain-probe");
    wait_idle(&s).await;
    assert!(m.count() == 1 && s.lock().window_start_seq == 0);
    let body = &m.bodies()[0];
    assert!(body["model"] == "m");
    let overlay = |field: &str| {
        options["body"]
            .get(field)
            .or_else(|| options["extraBody"].get(field))
    };
    let t = temperature.map(Value::from);
    let sampling = overlay("temperature")
        .or_else(|| options.get("temperature"))
        .or(t.as_ref());
    assert!(body.get("temperature") == sampling);
    if options.get("thinking").is_some() {
        assert!(body["thinking"]["type"] == "enabled");
    }
    if api == OpenAIResponses {
        assert!(body["store"] == false);
        let default =
            (reasoning || options.get("reasoningEffort").is_some()).then(encrypted_include);
        assert!(body.get("include") == options.get("include").or(default.as_ref()));
        if options.get("reasoningEffort").is_some() {
            assert!(body["reasoning"] == json!({"effort":"high","summary":"auto"}));
        }
        let input = json!([{"role":"user","content":[{"type":"input_text","text":"plain-probe"}]}]);
        assert!(body.get("input") == Some(overlay("input").unwrap_or(&input)));
    } else {
        assert!(body.get("include").is_none());
        if let Some(messages) = overlay("messages") {
            assert!(body.get("messages") == Some(messages));
        } else {
            let user = non_system(body);
            assert!(user.len() == 1 && user[0]["role"] == "user");
            if api == OpenAIChat {
                assert!(user[0]["content"] == "plain-probe");
            } else {
                assert!(user[0]["content"][0]["text"] == "plain-probe");
            }
        }
    }
    let plain = format!("HTTP 429: {DIAG_END}");
    let overprotected = !protected && s.info().last_error.as_deref() == Some(PUBLIC_RATE);
    let expected = if protected || overprotected {
        PUBLIC_RATE
    } else {
        &plain
    };
    let mut needles = diagnostic_needles();
    if !protected && !overprotected {
        needles.retain(|n| n != DIAG_END);
    }
    let case = F2Case {
        sid: &s.id,
        end: expected,
        retry: None,
        note: None,
        needles: &needles,
    };
    let (a, n) = terminal_frames(&conn, &notes, vec![], &case).await;
    check_terminal(&s, &a, &n, &case, &F2History::Text);
    reopen_f2(&hub, &s, &conn, &notes, &case, &F2History::Text).await;
    check_f2_log(log, &[]);
    !overprotected
}

async fn option_sources(log: &PrivateLog, options: Value, log_needles: &mut Vec<String>) {
    for source in ["new", "legacy", "goal", "tool", "summary", "window"] {
        let m = mock(Arc::new(move |n, _| match (source, n) {
            ("new", 0) => diagnostic_retry(),
            ("tool", 0) => Reply::Tools(vec![tool(
                "shot",
                "read",
                json!({"purpose":"check","path":"shot.png"}),
            )]),
            _ => Reply::Status(RATE_LIMIT, DIAG_END.into()),
        }))
        .await;
        let mut cfg = api_config(&m, OpenAIChat, matches!(source, "new" | "tool"));
        cfg.agents.get_mut(BUILD).unwrap().options = options.as_object().unwrap().clone();
        let (hub, s) = diagnostic_session(cfg, if source == "new" { 2 } else { 1 }).await;
        let conn = attached_conn(&hub, &s).await;
        let notes = notifications(&hub).await;
        let image = tiny_png(101);
        let mut needles = private_needles(&hub, &image);
        log_needles.extend_from_slice(&needles);
        needles.extend(diagnostic_needles());
        let mut msg = history_text("source-probe");
        let mut prefix_id = None;
        match source {
            "legacy" => {
                msg = ref_server::session::user_message(
                    MessageSource::Human,
                    "source-probe".into(),
                    vec![image.clone()],
                )
            }
            "goal" => {
                msg.goal_context = Some(ref_proto::GoalInjection {
                    text: "goal".into(),
                    images: vec![image.clone()],
                })
            }
            "tool" => {
                let path = std::path::Path::new(&s.info().cwd).join("shot.png");
                assert!(std::fs::write(path, STANDARD.decode(&image.data).unwrap()).is_ok());
            }
            "summary" => s.lock().messages.push(summary_row()),
            "window" => {
                let prefix = history_text("window-prefix");
                prefix_id = Some(prefix.id.clone());
                s.lock().messages.push(prefix);
                ref_server::ops::persist(&hub, &s);
                assert!(hub.store.flush().is_ok());
                let mut st = s.lock();
                st.messages.clear();
                st.window_start_seq = 1;
            }
            "new" => {}
            _ => unreachable!(),
        }
        let mut mid = msg.id.clone();
        let mut case = F2Case {
            sid: &s.id,
            end: PUBLIC_RATE,
            retry: None,
            note: None,
            needles: &needles,
        };
        let status;
        let mut prefix = Vec::new();
        if source == "new" {
            let began = ref_proto::now_ms();
            let req = image_prompt(&s, "source-probe", std::slice::from_ref(&image));
            let posted = call(&hub, &conn, req).await;
            mid = posted["message_id"]
                .as_str()
                .expect("missing prompt receipt")
                .into();
            status = diagnostic_status(&s, began).await;
            assert!(
                matches!(&status, SessionStatus::Retrying { error, .. } if error == PUBLIC_RATE)
            );
            case.retry = Some(&status);
            prefix = retry_notes(&notes, &case).await;
            let rows = messages(&s);
            assert!(m.count() == 1 && rows[0].prompt_images()[0].image.is_stub());
            check_retry_history(&rows, &F2History::New(&mid, &image), &needles);
            check_retry_gate(&s.info(), &case);
            retry_diagnostic(&hub, &s, &conn).await;
        } else {
            ref_server::engine::submit(&hub, &s, msg);
            wait_idle(&s).await;
        }
        let bodies = m.bodies();
        assert!(bodies.len() == 1 + usize::from(matches!(source, "new" | "tool")));
        for (n, body) in bodies.iter().enumerate() {
            let wire = body.to_string();
            assert!(wire.contains("source-probe") && body.get("include").is_none());
            assert!(body.get("temperature") == options.pointer("/body/temperature"));
            match source {
                "new" => assert!(wire.contains(&image.data) && wire.contains("![image1](file:///")),
                "legacy" | "goal" => assert!(wire.contains("[image omitted:")),
                "tool" => assert!(wire.contains(&image.data) == (n == 1)),
                "summary" => assert!(
                    non_system(body)[0]["content"]
                        .as_str()
                        .unwrap()
                        .contains("summary")
                ),
                "window" => {
                    assert!(s.lock().window_start_seq == 1 && !wire.contains("window-prefix"))
                }
                _ => unreachable!(),
            }
        }
        let (a, n) = terminal_frames(&conn, &notes, prefix, &case).await;
        let history = match source {
            "new" => F2History::New(&mid, &image),
            "legacy" => F2History::Legacy(&mid, &image),
            "goal" => F2History::Goal(&mid, &image),
            "tool" => {
                let mut done = a.iter().filter_map(|frame| match frame {
                    ServerFrame::Event {
                        event:
                            SessionEvent::Part {
                                message_id,
                                index,
                                part,
                            },
                        ..
                    } if shot_done(part) => Some((message_id, *index)),
                    _ => None,
                });
                let (id, i) = done.next().expect("missing tool completion");
                assert!(done.next().is_none(), "duplicate tool completion");
                F2History::Tool(id, i, &image)
            }
            "window" => F2History::Window(prefix_id.as_deref().expect("missing prefix")),
            "summary" => F2History::Text,
            _ => unreachable!(),
        };
        let evs = check_terminal(&s, &a, &n, &case, &history);
        if let Some(status) = case.retry {
            assert!(
                evs.iter()
                    .any(|e| matches!(e, SessionEvent::Info { info } if &info.status == status))
            );
        }
        reopen_f2(&hub, &s, &conn, &notes, &case, &history).await;
        check_f2_log(log, log_needles);
    }
}

#[tokio::test]
async fn attachment_plain_option_diagnostics() {
    let Some(log) = private_process("attachment_plain_option_diagnostics").await else {
        return;
    };
    check_diagnostic_field_controls();
    let include = encrypted_include();
    let mut mismatches = 0;
    for api in [OpenAIChat, OpenAIResponses, Anthropic] {
        let reasoning = api == OpenAIResponses;
        let base = if reasoning {
            json!({"store":false})
        } else {
            json!({})
        };
        assert!(option_diagnostic(&log, api, base.clone(), reasoning, None, false).await);
        let mut explicit = base;
        explicit["include"] = include.clone();
        mismatches +=
            usize::from(!option_diagnostic(&log, api, explicit, reasoning, None, false).await);
        let (canonical, t) = if api == Anthropic {
            (json!({}), Some(0.3))
        } else {
            (json!({"temperature":0.3}), None)
        };
        assert!(option_diagnostic(&log, api, canonical, false, t, false).await);
        for options in [
            json!({"body":{"temperature":0.3}}),
            json!({"extraBody":{"temperature":0.3}}),
        ] {
            mismatches +=
                usize::from(!option_diagnostic(&log, api, options, false, None, false).await);
        }
    }
    for options in [
        json!({"reasoningEffort":"high","reasoningSummary":"auto","include":include}),
        json!({"reasoningEffort":"high","reasoningSummary":"auto","include":include,
               "body":{"temperature":0.3}}),
    ] {
        mismatches += usize::from(
            !option_diagnostic(&log, OpenAIResponses, options, false, None, false).await,
        );
    }
    let replacement = json!([{"role":"user","content":"external"}]);
    for (api, options, reasoning) in [
        (
            OpenAIChat,
            json!({"body":{"temperature":0.3,"messages":replacement}}),
            false,
        ),
        (
            OpenAIResponses,
            json!({"body":{"temperature":0.3,"input":replacement}}),
            false,
        ),
        (
            OpenAIChat,
            json!({"extraBody":{"messages":replacement},"body":{"temperature":0.3}}),
            false,
        ),
        (
            OpenAIResponses,
            json!({"include":include,"body":{"input":replacement}}),
            true,
        ),
        (OpenAIResponses, json!({"include":["unknown"]}), true),
        (OpenAIResponses, json!({"include":include}), false),
        (OpenAIChat, json!({"body":{"temperature":"0.3"}}), false),
        (
            Anthropic,
            json!({"thinking":{"type":"enabled"},"body":{"temperature":0.3}}),
            false,
        ),
    ] {
        assert!(option_diagnostic(&log, api, options, reasoning, None, true).await);
    }
    let mut log_needles = Vec::new();
    option_sources(&log, json!({"include":include}), &mut log_needles).await;
    option_sources(&log, json!({"body":{"temperature":0.3}}), &mut log_needles).await;
    check_f2_log(&log, &log_needles);
    assert!(mismatches == 0, "F2_OPTIONS_OVERPROTECTED");
}

async fn unavailable_depot(log: &PrivateLog) {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let root = std::env::current_dir().unwrap().join("unavailable");
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut cfg = vision_config(&m);
    cfg.project_root = Some(dunce::canonicalize(&work).unwrap());
    let opts = hub_options(cfg, &root);
    std::fs::create_dir_all(&opts.data_dir).unwrap();
    std::fs::write(opts.data_dir.join("attachments"), ECHO_MARKER).unwrap();
    let hub = Hub::new(opts);
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let image = tiny_png(99);
    let needles = private_needles(&hub, &image);
    let req = image_prompt(&s, "unavailable", &[image]);
    let result = ref_server::api::handle(&hub, &hello_conn(&hub), req).await;
    assert!(matches!(result, Err(e) if e.code.is_none() && e.message ==
        "Attachment storage unavailable. Check the mount or restore a matching backup."));
    assert!(messages(&s).is_empty() && m.count() == 0);
    prompt(&hub, &s, "plain");
    wait_idle(&s).await;
    assert!(last_text(&s) == "ok" && m.count() == 1);
    assert_private(&log.take(), &needles);
}

#[tokio::test]
async fn attachment_errors_stay_private() {
    let Some(log) = private_process("attachment_errors_stay_private").await else {
        return;
    };
    for end in [
        RetryEnd::Exhaust,
        RetryEnd::Recover,
        RetryEnd::Abort,
        RetryEnd::ChangePermission,
    ] {
        private_retry(end, &log).await;
    }
    error_transports(&log).await;
    protected_sources(&log).await;
    unavailable_depot(&log).await;
}

fn check_compaction(evs: &[SessionEvent], needles: &[String], note: &str, error: Option<&str>) {
    assert_private(&json!(evs).to_string(), needles);
    let mut resets = 0;
    let mut done = 0;
    let mut notes = vec![];
    let mut errors = vec![];
    for ev in evs {
        match ev {
            SessionEvent::CompactionStream {
                reset,
                done: finished,
                note,
                ..
            } => {
                resets += usize::from(*reset);
                done += usize::from(*finished);
                if let Some(note) = note {
                    notes.push(note.as_str());
                }
            }
            SessionEvent::Error { text } => errors.push(text.as_str()),
            _ => {}
        }
    }
    assert_eq!((resets, done), (2, 1));
    assert!(notes == [note]);
    assert!(errors.into_iter().eq(error));
}

async fn summary_retry(log: &PrivateLog, automatic: bool, recover: bool) {
    let image = tiny_png(96);
    let data = image.data.clone();
    let m = mock(Arc::new(move |n, _| match n {
        1 if automatic => rate_limited(ECHO_MARKER),
        1 => rate_limited(&data),
        2 if !recover => rate_limited(ECHO_MARKER),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let mut cfg = vision_config(&m);
    if automatic {
        cfg.compaction.threshold = 500.0;
    }
    let (hub, s) = diagnostic_session(cfg, 2).await;
    let needles = private_needles(&hub, &image);
    let conn = attached_conn(&hub, &s).await;
    let req = image_prompt(&s, "attached", std::slice::from_ref(&image));
    if automatic {
        prompt(&hub, &s, "prior");
    } else {
        call(&hub, &conn, req.clone()).await;
    }
    wait_idle(&s).await;
    let notes = notifications(&hub).await;
    if automatic {
        // The sole image belongs to the tail, outside the summarized prefix.
        call(&hub, &conn, req).await;
    } else {
        let run = ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual);
        assert!(run.is_ok());
    }
    wait_session(&s, "summary retry", |s| {
        matches!(s.info().status, SessionStatus::Retrying { .. })
    })
    .await;
    let status = s.info().status;
    check_notes(&notes, &[], &needles);
    if !automatic {
        let path = original_path(&hub, &image);
        make_writable(&path);
        std::fs::remove_file(path).unwrap();
    }
    assert!(ref_server::engine::retry_now(&s));
    wait_idle(&s).await;
    let bodies = m.bodies();
    assert_eq!(bodies.len(), 3 + usize::from(automatic));
    for body in &bodies[1..3] {
        let wire = body.to_string();
        assert!(wire.contains(ref_server::compaction::SUMMARY_REQUEST));
        assert!(!wire.contains("file:///"));
    }
    assert_eq!(bodies[1].to_string().contains(&image.data), !automatic);
    assert_eq!(
        bodies[2].to_string().contains("[image unavailable]"),
        !automatic
    );
    assert_private(&log.take(), &needles);
    let retry_error = format!("Compaction failed: {PUBLIC_RATE}");
    assert!(matches!(
        &status, SessionStatus::Retrying { attempt: 1, error, .. } if error == &retry_error
    ));
    let evs = events(&conn);
    assert!(
        evs.iter()
            .any(|e| matches!(e, SessionEvent::Info { info } if info.status == status))
    );
    let failure = if automatic {
        format!("Automatic compaction failed: {PUBLIC_RATE}")
    } else {
        retry_error
    };
    check_compaction(
        &evs,
        &needles,
        &format!("Retrying after error (attempt 1): {PUBLIC_RATE}"),
        (!recover).then_some(failure.as_str()),
    );
    assert!(s.info().last_error.is_none() && s.info().status.is_idle());
    assert_eq!(
        messages(&s)
            .iter()
            .any(|msg| msg.source == MessageSource::Compaction),
        recover
    );
    if automatic {
        assert!(bodies[3].to_string().contains(&image.data));
        check_notes(&notes, &[(NotifyKind::TurnDone, None)], &needles);
    } else {
        assert_eq!(messages(&s).len(), 2 + usize::from(recover));
        check_notes(&notes, &[], &needles);
    }
}

async fn clipped_overflow(log: &PrivateLog, summary_succeeds: bool) {
    let image = tiny_png(97);
    let data = image.data.clone();
    let m = mock(Arc::new(move |n, _| match n {
        0 => Reply::Tools(vec![tool(
            "shot",
            "read",
            json!({"purpose":"check", "path":"shot.png"}),
        )]),
        1 => Reply::Text("prior".into()),
        4 if summary_succeeds => Reply::Text("new context".into()),
        _ => Reply::Status(TOO_LARGE, format!("{ECHO_MARKER} {data}")),
    }))
    .await;
    let (hub, s) = diagnostic_session(vision_config(&m), 1).await;
    let path = std::path::Path::new(&s.info().cwd).join("shot.png");
    std::fs::write(path, STANDARD.decode(&image.data).unwrap()).unwrap();
    prompt(&hub, &s, "read");
    wait_idle(&s).await;
    assert!(last_text(&s) == "prior");
    let conn = attached_conn(&hub, &s).await;
    let notes = notifications(&hub).await;
    let needles = private_needles(&hub, &image);
    prompt(&hub, &s, "next");
    wait_idle(&s).await;
    let bodies = m.bodies();
    assert_eq!(bodies.len(), 5 + usize::from(summary_succeeds));
    for body in &bodies[1..4] {
        assert!(body.to_string().contains(&image.data));
    }
    assert!(
        bodies[3]
            .to_string()
            .contains(ref_server::compaction::SUMMARY_REQUEST)
    );
    assert!(
        bodies[4]
            .to_string()
            .contains(ref_server::compaction::SUMMARY_REQUEST)
    );
    assert!(!bodies[4].to_string().contains("base64,"));
    let failure = if summary_succeeds {
        let rebuilt = bodies[5].to_string();
        assert!(rebuilt.contains("new context") && !rebuilt.contains("base64,"));
        format!(
            "The conversation exceeds the model's context window even after compaction: {PUBLIC_LIMIT}"
        )
    } else {
        format!(
            "Context window exceeded ({PUBLIC_LIMIT}) and compaction failed: history too large to summarize: {PUBLIC_LIMIT}"
        )
    };
    assert_private(&log.take(), &needles);
    check_compaction(
        &events(&conn),
        &needles,
        "History exceeded context limit; clipping oversized tool outputs and retrying…",
        Some(&failure),
    );
    check_failed(&s, &failure, &needles);
    check_notes(&notes, &[(NotifyKind::TurnError, Some(&failure))], &needles);
}

const SUMMARY_SYSTEM: &str = "isolated summary system";
const FIRST_TEXT: &str = "initial-probe";
const FIRST_REPLY: &str = "initial-answer";
const TAIL_TEXT: &str = "tail-probe";
const EXTERNAL_TEXT: &str = "main-replacement";

fn check_summary_wire(body: &Value, api: ApiKind, options: &Value) {
    let text = body.to_string();
    assert_private(&text, &[]);
    assert!(!text.contains(TAIL_TEXT) && !text.contains(EXTERNAL_TEXT));
    assert!(body["model"] == "small-wire" && body.get("tools").is_none());
    assert!(body.get("temperature") == options.pointer("/body/temperature"));
    assert!(body.get("previous_response_id") == options.get("previous_response_id"));
    let expected = [
        FIRST_TEXT,
        FIRST_REPLY,
        ref_server::compaction::SUMMARY_REQUEST,
    ];
    if api == OpenAIResponses {
        assert!(body["instructions"] == SUMMARY_SYSTEM);
        assert!(body["include"] == encrypted_include() && body.get("reasoning").is_none());
        let items = body["input"].as_array().expect("summary input");
        assert!(items.len() == expected.len());
        for (i, item) in items.iter().enumerate() {
            let kind = if i == 1 { "output_text" } else { "input_text" };
            assert!(
                item["content"]
                    .as_array()
                    .is_some_and(|parts| parts.len() == 1)
            );
            assert!(
                item["content"][0]["type"] == kind && item["content"][0]["text"] == expected[i]
            );
        }
    } else {
        assert!(api == OpenAIChat && body["messages"][0]["content"] == SUMMARY_SYSTEM);
        let input = non_system(body);
        assert!(
            input
                .iter()
                .map(|msg| msg["content"].as_str())
                .eq(expected.map(Some))
        );
    }
}

async fn text_overflow(
    log: &PrivateLog,
    main_options: Value,
    summary_api: ApiKind,
    summary_options: Value,
    main_protected: bool,
    summary_protected: bool,
) {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Text(FIRST_REPLY.into()),
        1 => Reply::Status(TOO_LARGE, DIAG_MAIN.into()),
        2 => diagnostic_retry(),
        _ => Reply::Status(RATE_LIMIT, DIAG_END.into()),
    }))
    .await;
    let mut cfg = api_config(&m, OpenAIChat, false);
    cfg.compaction.auto = false;
    cfg.agents.get_mut(BUILD).unwrap().options = main_options.as_object().unwrap().clone();
    cfg.providers.get_mut("mock").unwrap().models.insert(
        "small".into(),
        ref_config::ModelConfig {
            key: "small".into(),
            id: "small-wire".into(),
            name: "Small".into(),
            context: MOCK_CONTEXT,
            ..Default::default()
        },
    );
    let provider = if summary_api == OpenAIResponses {
        let mut other = cfg.providers["mock"].clone();
        other.id = "summary-responses".into();
        other.api = Some("responses".into());
        cfg.providers.insert(other.id.clone(), other);
        "summary-responses"
    } else {
        "mock"
    };
    cfg.agents.insert(
        "compaction".into(),
        ref_config::AgentConfig {
            name: "compaction".into(),
            hidden: true,
            prompt: SUMMARY_SYSTEM.into(),
            model: Some(ref_proto::ModelRef {
                provider: provider.into(),
                model: "small".into(),
                variant: None,
            }),
            options: summary_options.as_object().unwrap().clone(),
            ..Default::default()
        },
    );
    let (hub, s) = diagnostic_session(cfg, 2).await;
    prompt(&hub, &s, FIRST_TEXT);
    wait_idle(&s).await;
    assert!(m.count() == 1 && last_text(&s) == FIRST_REPLY && s.info().last_error.is_none());
    let conn = attached_conn(&hub, &s).await;
    let notes = notifications(&hub).await;
    let began = ref_proto::now_ms();
    prompt(&hub, &s, TAIL_TEXT);
    let status = diagnostic_status(&s, began).await;
    assert!(m.count() == 3);
    {
        let st = s.lock();
        assert!(st.window_start_seq == 0 && st.info.goal.is_none());
        assert!(st.messages.len() == 3);
        for (msg, text) in st.messages.iter().zip([FIRST_TEXT, FIRST_REPLY, TAIL_TEXT]) {
            assert!(msg.goal_context.is_none() && msg.source == MessageSource::Human);
            assert!(matches!(&msg.parts[..], [Part::Text { text: t, .. }] if t == text));
        }
    }
    let t_case = !summary_protected && summary_options == json!({"body":{"temperature":0.3}});
    let overprotected = t_case
        && matches!(&status, SessionStatus::Retrying { error, .. }
        if error == &format!("Compaction failed: {PUBLIC_RATE}"));
    let mut needles = diagnostic_needles();
    if !main_protected {
        needles.retain(|n| n != DIAG_MAIN);
    }
    if !summary_protected && !overprotected {
        needles.retain(|n| n != DIAG_RETRY && n != DIAG_END);
    }
    let (retry, end) = if summary_protected || overprotected {
        (PUBLIC_RATE.into(), PUBLIC_RATE.into())
    } else {
        (
            format!("HTTP 429: {DIAG_RETRY}"),
            format!("HTTP 429: {DIAG_END}"),
        )
    };
    let retry_error = format!("Compaction failed: {retry}");
    assert!(matches!(&status, SessionStatus::Retrying { error, .. } if error == &retry_error));
    let main = if main_protected {
        PUBLIC_LIMIT.into()
    } else {
        format!("HTTP 413: {DIAG_MAIN}")
    };
    let note = format!("Retrying after error (attempt 1): {retry}");
    let failure = format!("Context window exceeded ({main}) and compaction failed: {end}");
    let case = F2Case {
        sid: &s.id,
        end: &failure,
        retry: Some(&status),
        note: Some(&note),
        needles: &needles,
    };
    let prefix = retry_notes(&notes, &case).await;
    check_retry_history(&messages(&s), &F2History::Text, &needles);
    assert!(m.count() == 3);
    check_retry_gate(&s.info(), &case);
    retry_diagnostic(&hub, &s, &conn).await;
    let bodies = m.bodies();
    assert!(bodies.len() == 4 && bodies[0]["model"] == "m" && bodies[1]["model"] == "m");
    if main_options.pointer("/body/messages").is_some() {
        assert!(bodies[1]["messages"] == json!([{"role":"user","content":EXTERNAL_TEXT}]));
    } else {
        let main = non_system(&bodies[1]);
        assert!(main.len() == 3 && main[2]["content"] == TAIL_TEXT);
    }
    for body in &bodies[2..] {
        check_summary_wire(body, summary_api, &summary_options);
    }
    assert!(
        messages(&s).len() == 4
            && messages(&s)
                .iter()
                .all(|m| m.source != MessageSource::Compaction)
    );
    let (a, n) = terminal_frames(&conn, &notes, prefix, &case).await;
    let evs = check_terminal(&s, &a, &n, &case, &F2History::Text);
    check_compaction(&evs, &needles, &note, Some(&failure));
    let steps = evs.iter().filter_map(|event| match event {
        SessionEvent::CompactionStream {
            reset: true,
            done: false,
            note: None,
            ..
        } => Some(0),
        SessionEvent::Info { info } if info.status == status => Some(1),
        SessionEvent::CompactionStream {
            reset: true,
            done: false,
            note: Some(_),
            ..
        } => Some(2),
        SessionEvent::CompactionStream {
            reset: false,
            done: true,
            ..
        } => Some(3),
        SessionEvent::Error { .. } => Some(4),
        _ => None,
    });
    let mut steps: Vec<_> = steps.collect();
    steps.dedup(); // Info can repeat while a title completes.
    assert!(steps == [0, 1, 2, 3, 4]);
    reopen_f2(&hub, &s, &conn, &notes, &case, &F2History::Text).await;
    check_f2_log(log, &[]);
    assert!(!overprotected, "F2_SUMMARY_OVERPROTECTED");
}

async fn check_sticky_disk(hub: &Arc<Hub>, s: &Arc<Session>, expected: &[ref_proto::Message]) {
    let hub = hub.clone();
    let s = s.clone();
    let rows = tokio::task::spawn_blocking(move || history_rows(&hub, &s))
        .await
        .unwrap_or_else(|_| panic!("sticky history worker"));
    assert!(rows.len() == expected.len(), "sticky history length");
    for (i, (seq, id, time, data, layout)) in rows.into_iter().enumerate() {
        let msg = &expected[i];
        assert!(
            seq == i as i64 && id == msg.id && time == msg.time,
            "sticky history columns"
        );
        let value: Value =
            serde_json::from_str(&data).unwrap_or_else(|_| panic!("sticky history data"));
        assert!(value == json!(msg), "sticky history message");
        let layout = layout.expect("missing sticky layout");
        let meta: ref_proto::MessageLayoutMeta =
            serde_json::from_str(&layout).unwrap_or_else(|_| panic!("invalid sticky layout"));
        assert!(
            meta == ref_proto::compute_layout_meta(i as u64, msg),
            "sticky history layout"
        );
    }
}

async fn retry_scope_is_sticky(log: &PrivateLog) {
    for protected in [true, false] {
        let m = mock(Arc::new(|n, _| match n {
            0 => diagnostic_retry(),
            _ => Reply::Status(RATE_LIMIT, DIAG_END.into()),
        }))
        .await;
        let cfg = config(&m.url);
        assert!(
            cfg.agents[BUILD].options.is_empty()
                && cfg.providers["mock"].models["m"].options.is_empty()
        );
        let (hub, s) = diagnostic_session(cfg, 2).await;
        let conn = attached_conn(&hub, &s).await;
        let notes = notifications(&hub).await;
        let mut msg = history_text("sticky-probe");
        if protected {
            msg.source = MessageSource::Compaction;
        }
        let began = ref_proto::now_ms();
        assert!(!ref_server::engine::submit(&hub, &s, msg.clone()));
        let (run_id, cfg, agent, model, cwd) = {
            let st = s.lock();
            (
                st.run.as_ref().expect("missing sticky run").id,
                st.cfg.clone(),
                st.info.agent.clone(),
                st.info.model.clone(),
                st.info.cwd.clone(),
            )
        };
        let status = diagnostic_status(&s, began).await;
        assert!(m.count() == 1);
        let (retry, end) = if protected {
            (PUBLIC_RATE.into(), PUBLIC_RATE.into())
        } else {
            (
                format!("HTTP 429: {DIAG_RETRY}"),
                format!("HTTP 429: {DIAG_END}"),
            )
        };
        assert!(matches!(&status, SessionStatus::Retrying { error, .. } if error == &retry));
        let mut needles = diagnostic_needles();
        if !protected {
            needles.retain(|n| n == DIAG_MAIN);
        }
        let case = F2Case {
            sid: &s.id,
            end: &end,
            retry: Some(&status),
            note: None,
            needles: &needles,
        };
        let prefix = retry_notes(&notes, &case).await;
        assert!(m.count() == 1);
        if protected {
            // Establish the committed summary before replacing it. Human titles may save concurrently.
            check_sticky_disk(&hub, &s, std::slice::from_ref(&msg)).await;
        }
        let next = {
            let mut st = s.lock();
            check_retry_gate(&st.info, &case);
            check_retry_history(&st.messages, &F2History::Text, &needles);
            assert!(
                hub.session(&s.id)
                    .is_some_and(|live| Arc::ptr_eq(&live, &s))
            );
            assert!(!st.closed && st.queue.is_empty());
            assert!(
                st.run
                    .as_ref()
                    .is_some_and(|r| r.id == run_id && !r.cancel.is_cancelled())
            );
            assert!(Arc::ptr_eq(&st.cfg, &cfg));
            assert!(st.info.agent == agent && st.info.model == model && st.info.cwd == cwd);
            assert!(st.window_start_seq == 0 && st.info.goal.is_none());
            assert!(st.messages.len() == 1);
            let only = &st.messages[0];
            assert!(only.id == msg.id && only.role == Role::User && only.source == msg.source);
            assert!(only.goal_context.is_none());
            assert!(matches!(&only.parts[..], [Part::Text { text, .. }] if text == "sticky-probe"));
            assert!(json!(only) == json!(msg));
            // Test-only: weaken the next draft in this retry loop, never rebind a saved id.
            let next = if protected {
                let next = ref_proto::Message {
                    id: ref_server::util::new_msg_id(),
                    source: MessageSource::Human,
                    ..msg.clone()
                };
                assert!(!next.id.is_empty() && next.id != msg.id);
                st.messages[0] = next.clone();
                next
            } else {
                msg.clone()
            };
            assert!(matches!(&st.messages[..], [m] if m.role == Role::User
                && m.source == MessageSource::Human && json!(m) == json!(next)));
            check_retry_history(&st.messages, &F2History::Text, &needles);
            next
        };
        assert!(m.count() == 1);
        check_retry_gate(&s.info(), &case);
        retry_diagnostic(&hub, &s, &conn).await;
        assert!(
            s.info().last_error.as_deref() == Some(case.end),
            "sticky terminal error"
        );
        let bodies = m.bodies();
        assert!(bodies.len() == 2 && bodies[0]["messages"] == bodies[1]["messages"]);
        assert!(bodies[0]["model"] == "m" && bodies[1]["model"] == "m");
        let user = non_system(&bodies[1]);
        assert!(
            user.len() == 1 && user[0]["role"] == "user" && user[0]["content"] == "sticky-probe"
        );
        let (a, n) = terminal_frames(&conn, &notes, prefix, &case).await;
        let evs = check_terminal(&s, &a, &n, &case, &F2History::Text);
        assert!(
            evs.iter()
                .any(|e| matches!(e, SessionEvent::Info { info } if info.status == status))
        );
        let expected = messages(&s);
        let [first, last] = expected.as_slice() else {
            panic!("sticky terminal history");
        };
        assert!(json!(first) == json!(next));
        assert!(last.role == Role::Assistant && last.error.as_deref() == Some(case.end));
        assert!(last.id != msg.id && last.id != next.id);
        if protected {
            assert!(expected.iter().all(|m| m.id != msg.id));
        }
        for event in &evs {
            if let SessionEvent::Removed { message_id } = event {
                assert!(message_id != &msg.id && message_id != &next.id && message_id != &last.id);
            }
        }
        reopen_f2(&hub, &s, &conn, &notes, &case, &F2History::Text).await;
        let reopened = hub.session(&s.id).expect("missing reopened sticky session");
        assert!(!Arc::ptr_eq(&reopened, &s));
        {
            let st = reopened.lock();
            assert!(st.window_start_seq == 0 && json!(st.messages) == json!(expected));
        }
        check_sticky_disk(&hub, &reopened, &expected).await;
        check_f2_log(log, &[]);
    }
}

#[tokio::test]
async fn attachment_summary_inherits_main_scope() {
    let Some(log) = private_process("attachment_summary_inherits_main_scope").await else {
        return;
    };
    let external = json!({"body":{"messages":[{"role":"user","content":EXTERNAL_TEXT}]}});
    let sampling = json!({"body":{"temperature":0.3}});
    text_overflow(&log, external.clone(), OpenAIChat, json!({}), true, true).await; // I
    text_overflow(&log, json!({}), OpenAIChat, json!({}), false, false).await; // P
    let prior = json!({"previous_response_id":"summary-prior"});
    text_overflow(&log, json!({}), OpenAIChat, prior, false, true).await; // S
    let include = json!({"include":encrypted_include()});
    text_overflow(&log, json!({}), OpenAIResponses, include, false, true).await; // X
    text_overflow(&log, external, OpenAIChat, sampling.clone(), true, true).await; // J
    retry_scope_is_sticky(&log).await;
    text_overflow(&log, json!({}), OpenAIChat, sampling, false, false).await; // T
    check_f2_log(&log, &[]);
}

#[tokio::test]
async fn attachment_compaction_errors_stay_private() {
    let Some(log) = private_process("attachment_compaction_errors_stay_private").await else {
        return;
    };
    for recover in [false, true] {
        summary_retry(&log, false, recover).await;
        summary_retry(&log, true, recover).await;
        clipped_overflow(&log, recover).await;
    }
}

#[tokio::test]
async fn attachment_retries_recheck_objects_for_turns_and_summaries() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    for compact in [false, true] {
        let m = mock(Arc::new(move |n, _| {
            if n == usize::from(compact) {
                Reply::StatusWithHeaders(
                    429,
                    vec![("retry-after".into(), "30".into())],
                    r#"{"error":{"message":"slow down"}}"#.into(),
                )
            } else {
                Reply::Text("ok".into())
            }
        }))
        .await;
        let (hub, work) = hub(vision_config(&m), "attachment-retry");
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        let img = tiny_png(31);
        let req = image_prompt(&s, "retry", std::slice::from_ref(&img));
        if let Err(err) = ref_server::api::handle(&hub, &hello_conn(&hub), req).await {
            let kind = match err.message.as_str() {
                "Image processing is busy. Try again." => "busy",
                "Image attachment is damaged." => "damaged",
                "Image attachment is missing." => "missing",
                "session store is not available" => "store",
                msg if msg.starts_with("Attachment storage unavailable.") => "depot",
                _ => "other",
            };
            let data = &hub.opts.data_dir;
            let probe = |p: &std::path::Path| p.try_exists().map_err(|e| e.kind());
            let marker = probe(&data.join("attachments").join(".store-id"));
            let writer = probe(&data.join(".attachments-write.lock"));
            let published = probe(&original_path(&hub, &img));
            panic!(
                "retry prompt: compact={compact} kind={kind} code={:?} \
                 marker={marker:?} writer={writer:?} published={published:?}",
                err.code
            );
        }
        if compact {
            wait_idle(&s).await;
            ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual).unwrap();
        }
        wait_session(&s, "retrying", |s| {
            matches!(s.lock().info.status, SessionStatus::Retrying { .. })
        })
        .await;
        let path = original_path(&hub, &img);
        make_writable(&path);
        std::fs::remove_file(path).unwrap();
        assert!(ref_server::engine::retry_now(&s));
        wait_idle(&s).await;
        let bodies = m.bodies();
        assert_eq!(bodies.len(), 2 + usize::from(compact));
        let first = bodies[usize::from(compact)].to_string();
        assert!(first.contains(&img.data));
        assert_eq!(first.contains("file:///"), !compact);
        let second = bodies.last().unwrap().to_string();
        assert!(!second.contains("file:///") && !second.contains("base64,"));
        assert!(second.contains("[image unavailable]"));
    }
}

#[tokio::test]
async fn changed_attachment_permissions_abort_retry_before_sending() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, _| {
        Reply::StatusWithHeaders(
            429,
            vec![("retry-after".into(), "30".into())],
            r#"{"error":{"message":"slow down"}}"#.into(),
        )
    }))
    .await;
    let (hub, work) = hub(vision_config(&m), "attachment-config");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let req = image_prompt(&s, "retry", &[tiny_png(30)]);
    call(&hub, &hello_conn(&hub), req).await;
    wait_session(&s, "retrying", |s| {
        matches!(s.lock().info.status, SessionStatus::Retrying { .. })
    })
    .await;
    Arc::make_mut(&mut s.lock().cfg).permission = perms(json!({"read": "deny"}));
    assert!(ref_server::engine::retry_now(&s));
    wait_idle(&s).await;
    assert_eq!(m.count(), 1);
    assert!(s.info().last_error.unwrap().contains("please retry"));
}

#[tokio::test]
async fn frontends_get_image_stubs_and_undo_returns_the_bytes() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "c1",
            "read",
            json!({"purpose": "p", "path": "shot.png"}),
        )]),
        _ => Reply::Text("seen".into()),
    }))
    .await;
    let (hub, work) = hub(vision_config(&m), "image-stubs");
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(b"tool screenshot bytes");
    std::fs::write(work.join("shot.png"), &png).unwrap();
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);
    conn.lock().fg.insert(s.id.clone());
    let pasted = tiny_png(10);
    let req = ref_proto::Request::Prompt {
        session_id: s.id.clone(),
        text: "look [Image 1]".into(),
        images: vec![pasted.clone()],
    };
    call(&hub, &conn, req).await;
    wait_idle(&s).await;
    // Tool images stay inline; both kinds still reach the vision model.
    let tool_img = tool_parts(&s)
        .into_iter()
        .find_map(|p| match p {
            Part::Tool { images, .. } => images.into_iter().next(),
            _ => None,
        })
        .expect("read returned the image");
    assert!(!tool_img.data.is_empty());
    let bodies = m.bodies();
    assert!(bodies.iter().any(|b| b.to_string().contains(&pasted.data)));
    assert!(
        bodies
            .iter()
            .any(|b| b.to_string().contains(&tool_img.data))
    );
    // ... but neither events nor the snapshot carry them to frontends.
    let events = serde_json::to_string(&conn.out.drain()).unwrap();
    assert!(events.contains("image/png"), "image stubs are still sent");
    assert!(!events.contains(&pasted.data) && !events.contains(&tool_img.data));
    assert!(!events.contains("blob:v1:") && !events.contains("file:///"));
    assert!(!events.contains("\"resource\":"));
    let needles = private_needles(&hub, &pasted);
    assert_private(&events, &needles);
    wait_until("title request", TIMEOUT, || !m.titles().is_empty()).await;
    let titles = m.titles();
    assert_eq!(titles.len(), 1);
    assert_private(&titles[0].to_string(), &needles);
    let snap = call(&hub, &conn, attach_request(&s, None)).await;
    // Stubs carry an id (and the decoded size); GetImage returns the bytes.
    let msgs: Vec<ref_proto::Message> =
        serde_json::from_value(snap["snapshot"]["messages"].clone())
            .unwrap_or_else(|_| panic!("invalid test snapshot"));
    let stubs: Vec<ref_proto::ImageData> = msgs
        .iter()
        .flat_map(|m| m.parts.iter())
        .flat_map(|p| match p {
            Part::Image { image, .. } => vec![image.clone()],
            Part::Tool { images, .. } => images.clone(),
            _ => vec![],
        })
        .collect();
    assert_eq!(stubs.len(), 2);
    assert!(stubs.iter().all(|i| i.is_stub() && i.id.is_some()));
    assert_eq!(
        stubs[0].size,
        Some(STANDARD.decode(&pasted.data).unwrap().len() as u64)
    );
    assert_eq!(stubs[1].size, Some(png.len() as u64));
    let get = |id: &str| ref_proto::Request::GetImage {
        session_id: s.id.clone(),
        image_id: id.into(),
    };
    let expected = [
        json!({"image": pasted, "resource": "original-v1"}),
        json!({"image": {"mime": "image/png", "data": tool_img.data}}),
    ];
    for (stub, reply) in stubs.iter().zip(&expected) {
        let id = stub.id.as_deref().unwrap();
        assert!(matches!(ref_proto::parse_image_id(id), Some((_, _, 0))));
        assert!(&call(&hub, &conn, get(id)).await == reply);
    }
    assert!(
        ref_server::api::handle(&hub, &conn, get("nonsense"))
            .await
            .is_err()
    );
    assert!(
        ref_server::api::handle(&hub, &conn, get(&format!("{}:0:5", msgs[0].id)))
            .await
            .is_err()
    );
    let snap = snap.to_string();
    assert!(
        snap.contains("image/png")
            && !snap.contains(&pasted.data)
            && !snap.contains(&tool_img.data)
    );
    assert!(!snap.contains("blob:v1:") && !snap.contains("file:///"));
    assert!(!snap.contains("\"resource\":"));
    assert_private(&snap, &needles);
    check_original(&hub, &s, &pasted);
    // Session closed: the image is read from the store.
    ref_server::ops::close_session(&hub, &s).await;
    assert!(hub.session(&s.id).is_none());
    for (stub, reply) in stubs.iter().zip(&expected) {
        let id = stub.id.as_deref().unwrap();
        assert!(&call(&hub, &conn, get(id)).await == reply);
    }
    let r = call(&hub, &conn, attach_request(&s, None)).await;
    assert!(r["snapshot"]["info"]["id"] == s.id.as_str());
    let s = hub.session(&s.id).expect("live again");
    // A stub sent back as a prompt image is rejected.
    let stub = ref_proto::ImageData {
        mime: "image/png".into(),
        data: String::new(),
        ..Default::default()
    };
    let e = ref_server::api::handle(
        &hub,
        &conn,
        ref_proto::Request::Prompt {
            session_id: s.id.clone(),
            text: "x".into(),
            images: vec![stub],
        },
    )
    .await;
    assert!(e.is_err());
    // Undo returns the prompt with its image bytes.
    let r = call(&hub, &conn, undo_request(&s, None)).await;
    assert!(r == json!({"text": "look [Image 1]", "images": [pasted]}));
}

#[tokio::test]
async fn history_is_served_in_pages() {
    let (_m, hub, _, s) = run_turn(Arc::new(|_, _| Reply::Text("ok".into())), "pages").await;
    let conn = hello_conn(&hub);
    {
        let mut st = s.lock();
        for i in 0..250 {
            st.messages.push(ref_server::session::user_message(
                MessageSource::Human,
                format!("p{i}"),
                vec![],
            ));
        }
    }
    let texts = |v: &serde_json::Value| -> Vec<String> {
        let msgs: Vec<ref_proto::Message> = serde_json::from_value(v.clone()).unwrap();
        msgs.iter().map(|m| m.raw_text()).collect()
    };
    let attach = |limit| attach_request(&s, limit);
    // Newest page first (default 100).
    let r = call(&hub, &conn, attach(None)).await;
    let page = texts(&r["snapshot"]["messages"]);
    assert_eq!(
        (page.len(), page[0].as_str(), page[99].as_str()),
        (100, "p150", "p249")
    );
    assert_eq!(r["snapshot"]["more_before"], true);
    // Older pages before a given message, down to the start.
    let first_id = |msgs: &serde_json::Value| msgs[0]["id"].as_str().unwrap().to_string();
    let older = |before: String, limit| ref_proto::Request::Messages {
        session_id: s.id.clone(),
        before: Some(before),
        start_seq: None,
        end_seq: None,
        limit,
    };
    let r2 = call(
        &hub,
        &conn,
        older(first_id(&r["snapshot"]["messages"]), None),
    )
    .await;
    let page = texts(&r2["messages"]);
    assert_eq!(
        (page.len(), page[0].as_str(), page[99].as_str()),
        (100, "p50", "p149")
    );
    assert_eq!(r2["more_before"], true);
    let r3 = call(&hub, &conn, older(first_id(&r2["messages"]), Some(500))).await;
    assert_eq!(texts(&r3["messages"]).len(), 50);
    assert_eq!(r3["more_before"], false);
    // Limits are clamped; unknown anchors are errors.
    let r = call(&hub, &conn, attach(Some(0))).await;
    assert_eq!(texts(&r["snapshot"]["messages"]), ["p249"]);
    assert!(
        ref_server::api::handle(&hub, &conn, older("nope".into(), None))
            .await
            .is_err()
    );
    // Large messages: the page stops at about 1 MiB.
    {
        let mut st = s.lock();
        for i in 0..20 {
            st.messages.push(ref_server::session::user_message(
                MessageSource::Human,
                format!("big{i} {}", "x".repeat(200_000)),
                vec![],
            ));
        }
    }
    let r = call(&hub, &conn, attach(None)).await;
    let n = r["snapshot"]["messages"].as_array().unwrap().len();
    assert!((5..=7).contains(&n), "{n}");
    // Reset events (undo) carry the newest page only.
    let _ = conn.out.drain();
    call(&hub, &conn, undo_request(&s, None)).await;
    let reset = conn.out.drain().into_iter().find_map(|f| match f {
        ref_proto::ServerFrame::Event {
            event:
                SessionEvent::Reset {
                    messages,
                    more_before,
                    ..
                },
            ..
        } => Some((messages.len(), more_before)),
        _ => None,
    });
    let (len, more) = reset.expect("reset event");
    assert!(len < 269 && more, "{len}");
}

fn sent_image(body: &Value) -> String {
    let wire = body.to_string();
    let (_, rest) = wire.split_once("base64,").expect("upstream visual");
    rest.split_once('"').expect("image boundary").0.into()
}

async fn learn_once(log: &PrivateLog, summary: bool, bytes: bool) {
    use rand::{RngCore, SeedableRng};

    let first = usize::from(summary);
    let m = mock(Arc::new(move |n, body| {
        if n < first {
            return Reply::Text("earlier".into());
        }
        let data = sent_image(body);
        let hint = if bytes {
            "image exceeds maximum: 360000 bytes > 160000 bytes"
        } else {
            "image dimensions exceed max allowed size: 160 pixels"
        };
        Reply::Status(RATE_LIMIT, format!("{} {ECHO_MARKER} {hint}", &data[..32]))
    }))
    .await;
    let mut cfg = vision_config(&m);
    let mut provider = cfg.providers.remove("mock").unwrap();
    provider.id = format!("learn-{summary}-{bytes}");
    cfg.model.as_mut().unwrap().provider = provider.id.clone();
    cfg.providers.insert(provider.id.clone(), provider);
    // A learned cap retries even when the first ordinary error is terminal.
    let (hub, s) = diagnostic_session(cfg, 1).await;
    let mut noise = vec![0; 400 * 200 * 3];
    rand::rngs::StdRng::seed_from_u64(18).fill_bytes(&mut noise);
    let pixels = image::RgbImage::from_raw(400, 200, noise).unwrap();
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(pixels)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let image = ImageData::new("image/png", STANDARD.encode(png.into_inner()));
    let mut needles = private_needles(&hub, &image);
    let conn = attached_conn(&hub, &s).await;
    let request = image_prompt(&s, "learn", std::slice::from_ref(&image));
    call(&hub, &conn, request).await;
    wait_idle(&s).await;
    if summary {
        assert!(last_text(&s) == "earlier");
        let run = ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual);
        assert!(run.is_ok());
        wait_idle(&s).await;
    }
    let bodies = m.bodies();
    assert_eq!(bodies.len(), first + 2);
    assert!(sent_image(&bodies[first]) == image.data);
    let reduced = sent_image(&bodies[first + 1]);
    assert!(reduced.len() < image.data.len());
    if bytes {
        assert!(image.data.len() > 160_000 && reduced.len() <= 144_000);
    } else {
        let pixels = image::load_from_memory(&STANDARD.decode(&reduced).unwrap()).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (160, 80));
    }
    for body in &bodies[first..] {
        assert_eq!(body.to_string().contains("file:///"), !summary);
    }
    needles.push(reduced[..32].into());
    assert_private(&log.take(), &needles);
    let evs = events(&conn);
    assert_private(&json!(evs).to_string(), &needles);
    assert!(
        !evs.iter().any(|ev| matches!(ev, SessionEvent::Info { info }
        if matches!(info.status, SessionStatus::Retrying { .. })))
    );
    if summary {
        let failure = format!("Compaction failed: {PUBLIC_RATE}");
        check_compaction(
            &evs,
            &needles,
            "Provider rejected image count; adjusting image limit and retrying…",
            Some(&failure),
        );
        assert!(s.info().last_error.is_none());
    } else {
        check_failed(&s, PUBLIC_RATE, &needles);
    }
    check_original(&hub, &s, &image);
}

async fn retry_hint_priority(log: &PrivateLog) {
    for seconds in [30, 60, 90, 0] {
        let m = mock(Arc::new(|n, _| match n {
            0 => rate_limited(&format!("{ECHO_MARKER} Please try again in 90s")),
            _ => Reply::Text("ok".into()),
        }))
        .await;
        let mut cfg = vision_config(&m);
        cfg.retry_respect_headers = seconds == 30;
        cfg.retry_respect_body_fields = matches!(seconds, 30 | 60);
        cfg.retry_parse_error_text = seconds != 0;
        let (hub, s) = diagnostic_session(cfg, 2).await;
        let conn = attached_conn(&hub, &s).await;
        let image = tiny_png(98);
        let needles = private_needles(&hub, &image);
        let began = ref_proto::now_ms();
        call(&hub, &conn, image_prompt(&s, "hint", &[image])).await;
        if seconds > 0 {
            wait_session(&s, "retry hint", |s| {
                matches!(s.info().status, SessionStatus::Retrying { .. })
            })
            .await;
            assert!(ref_server::engine::retry_now(&s));
        }
        wait_idle(&s).await;
        assert_eq!(m.count(), 2);
        assert!(last_text(&s) == "ok");
        let evs = events(&conn);
        let retry = evs.iter().find_map(|ev| match ev {
            SessionEvent::Info { info } => match &info.status {
                SessionStatus::Retrying { next_at, error, .. } => Some((*next_at, error)),
                _ => None,
            },
            _ => None,
        });
        let (deadline, error) = retry.expect("hint applied");
        let requested = seconds * 1000;
        assert!(deadline >= began + requested && deadline <= ref_proto::now_ms() + requested + 100);
        assert_private(&log.take(), &needles);
        assert_private(error, &needles);
        assert!(error == PUBLIC_RATE);
    }
}

#[tokio::test]
async fn attachment_learning_precedes_public_error() {
    let Some(log) = private_process("attachment_learning_precedes_public_error").await else {
        return;
    };
    for summary in [false, true] {
        for bytes in [false, true] {
            learn_once(&log, summary, bytes).await;
        }
    }
    retry_hint_priority(&log).await;
}

#[tokio::test]
async fn stated_image_limit_is_learned_and_the_request_resent() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Status(400, r#"{"error":{"message":"messages.0.content.1.image.source.base64.data: At least one of the image dimensions exceed max allowed size: 1000 pixels"}}"#.into()),
        _ => Reply::Text("seen".into()),
    }))
    .await;
    let (hub, work) = hub(vision_config(&m), "image-limit");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);
    let mut png = Vec::new();
    let img = image::RgbImage::from_fn(1200, 300, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 7])
    });
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let pasted = ref_proto::ImageData::new(
        "image/png",
        base64::engine::general_purpose::STANDARD.encode(&png),
    );
    let req = ref_proto::Request::Prompt {
        session_id: s.id.clone(),
        text: "look".into(),
        images: vec![pasted.clone()],
    };
    call(&hub, &conn, req).await;
    wait_idle(&s).await;
    assert_eq!(last_text(&s), "seen");
    // Resent at once (no backoff, not counted as a failure) with the image fit to 1000px.
    let bodies = m.bodies();
    assert_eq!(bodies.len(), 2);
    let sent = |b: &serde_json::Value| -> (u32, u32) {
        let s = b.to_string();
        let start = s.find("base64,").expect("image in request") + 7;
        let data = &s[start..start + s[start..].find('"').unwrap()];
        let img = image::load_from_memory(
            &base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap(),
        )
        .unwrap();
        (img.width(), img.height())
    };
    assert_eq!(sent(&bodies[0]), (1200, 300));
    assert_eq!(sent(&bodies[1]), (1000, 250));
    for b in &bodies {
        assert_eq!(b.to_string().matches("![image1](file:///").count(), 1);
    }
    check_original(&hub, &s, &pasted);
}

#[tokio::test]
async fn export_expands_tilde_and_backslash_tilde() {
    let m = mock(Arc::new(|_, _| Reply::Text("exported answer".into()))).await;
    let home_dir = temp_dir("export-home");
    std::fs::create_dir_all(home_dir.join("sub")).unwrap();
    let home_for_hub = home_dir.clone();
    let (hub, work) = hub_with(config(&m.url), "export-tilde", move |opts| {
        opts.home = Some(home_for_hub);
    });
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "hello");
    wait_idle(&s).await;
    let conn = hello_conn(&hub);

    for (raw, expected) in [
        ("~/out.md", home_dir.join("out.md")),
        (r"~\sub\win_out.md", home_dir.join("sub").join("win_out.md")),
    ] {
        let r = call(
            &hub,
            &conn,
            ref_proto::Request::Export {
                session_id: s.id.clone(),
                path: raw.into(),
            },
        )
        .await;
        assert_eq!(r["path"], expected.to_string_lossy().as_ref());
        let body = std::fs::read_to_string(&expected).unwrap();
        assert!(body.contains("exported answer"), "{body}");
        assert!(
            !work.join("~").exists(),
            "must not create literal ~ under cwd"
        );
    }
}

#[tokio::test]
async fn retry_honors_retry_after_in_http_body_and_sse_error() {
    let cases = [
        (
            "body-hint",
            Reply::Status(
                429,
                r#"{"error":{"message":"Rate limit reached. Please try again in 0.15s"}}"#.into(),
            ),
        ),
        (
            "sse-hint",
            Reply::StreamError(json!({
                "code": "rate_limit_exceeded",
                "message": "Server busy, retry after 0.15s",
            })),
        ),
    ];
    for (tag, err_reply) in cases {
        let m = mock(Arc::new(move |n, _| {
            if n == 0 {
                err_reply.clone()
            } else {
                Reply::Text(format!("ok-{tag}"))
            }
        }))
        .await;
        let (hub, work) = hub(config(&m.url), tag);
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        let conn = attached_conn(&hub, &s).await;
        let start_ms = ref_proto::now_ms();
        let start = std::time::Instant::now();
        prompt(&hub, &s, "go");
        wait_idle(&s).await;
        let elapsed = start.elapsed();
        assert_eq!(last_text(&s), format!("ok-{tag}"), "{tag}");
        assert_eq!(m.count(), 2, "{tag}");
        assert!(elapsed >= Duration::from_millis(150), "{tag}: {elapsed:?}");
        let retrying = events(&conn).into_iter().any(|ev| {
            matches!(
                ev,
                SessionEvent::Info { info } if matches!(info.status, SessionStatus::Retrying { next_at, .. } if next_at >= start_ms + 140)
            )
        });
        assert!(retrying, "{tag}: expected SessionStatus::Retrying event");
    }
}

#[tokio::test]
async fn retry_hint_toggles_and_header_first_precedence() {
    // (a) Disabling retry_parse_error_text ignores body text hints.
    {
        let m = mock(Arc::new(|n, _| {
            if n == 0 {
                Reply::Status(
                    429,
                    r#"{"error":{"message":"Rate limit reached. Please try again in 30s"}}"#.into(),
                )
            } else {
                Reply::Text("ok-no-text".into())
            }
        }))
        .await;
        let mut cfg = config(&m.url);
        cfg.retry_parse_error_text = false;
        let (hub, work) = hub(cfg, "retry-no-text");
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        let conn = attached_conn(&hub, &s).await;
        let start_ms = ref_proto::now_ms();
        let start = std::time::Instant::now();
        prompt(&hub, &s, "go");
        wait_idle(&s).await;
        assert_eq!(last_text(&s), "ok-no-text");
        assert_eq!(m.count(), 2);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let retrying_fast = events(&conn).into_iter().any(|ev| {
            matches!(
                ev,
                SessionEvent::Info { info } if matches!(info.status, SessionStatus::Retrying { next_at, .. } if next_at < start_ms + 500)
            )
        });
        assert!(
            retrying_fast,
            "expected fast retry when parse_error_text is false"
        );
    }

    // (b) Disabling retry_respect_body_fields ignores JSON fields.
    {
        let m = mock(Arc::new(|n, _| {
            if n == 0 {
                Reply::Status(
                    429,
                    r#"{"error":{"message":"rate limit","retry_after":30}}"#.into(),
                )
            } else {
                Reply::Text("ok-no-body-field".into())
            }
        }))
        .await;
        let mut cfg = config(&m.url);
        cfg.retry_respect_body_fields = false;
        let (hub, work) = hub(cfg, "retry-no-body-field");
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        let conn = attached_conn(&hub, &s).await;
        let start_ms = ref_proto::now_ms();
        let start = std::time::Instant::now();
        prompt(&hub, &s, "go");
        wait_idle(&s).await;
        assert_eq!(last_text(&s), "ok-no-body-field");
        assert_eq!(m.count(), 2);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        let retrying_fast = events(&conn).into_iter().any(|ev| {
            matches!(
                ev,
                SessionEvent::Info { info } if matches!(info.status, SessionStatus::Retrying { next_at, .. } if next_at < start_ms + 500)
            )
        });
        assert!(
            retrying_fast,
            "expected fast retry when respect_body_fields is false"
        );
    }

    // (c) When header, body_field, and text are all present and enabled, header wins.
    {
        let m = mock(Arc::new(|n, _| {
            if n == 0 {
                Reply::StatusWithHeaders(
                    429,
                    vec![("retry-after".into(), "0.15".into())],
                    r#"{"error":{"message":"Rate limit reached. Please try again in 30s","retry_after":20}}"#.into(),
                )
            } else {
                Reply::Text("ok-header-wins".into())
            }
        }))
        .await;
        let (hub, work) = hub(config(&m.url), "retry-header-wins");
        let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
        let conn = attached_conn(&hub, &s).await;
        let start_ms = ref_proto::now_ms();
        let start = std::time::Instant::now();
        prompt(&hub, &s, "go");
        wait_idle(&s).await;
        let elapsed = start.elapsed();
        assert_eq!(last_text(&s), "ok-header-wins");
        assert_eq!(m.count(), 2);
        assert!(
            elapsed >= Duration::from_millis(140) && elapsed < Duration::from_secs(5),
            "{elapsed:?}"
        );
        let retrying_header = events(&conn).into_iter().any(|ev| {
            matches!(
                ev,
                SessionEvent::Info { info } if matches!(info.status, SessionStatus::Retrying { next_at, .. } if next_at >= start_ms + 140 && next_at < start_ms + 5000)
            )
        });
        assert!(
            retrying_header,
            "expected header delay (150ms) to beat body/text (20s/30s)"
        );
    }
}

#[tokio::test]
async fn active_window_range_paging_get_image_and_cross_compaction_undo() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "active-window");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let img_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";
    {
        let mut st = s.lock();
        let mut m0 = ref_server::session::user_message(
            MessageSource::Human,
            "first prompt".into(),
            vec![ref_proto::ImageData::new("image/png", img_b64)],
        );
        m0.id = "msg_0".into();
        st.messages.push(m0);
        for i in 1..5 {
            let mut msg =
                ref_server::session::user_message(MessageSource::Human, format!("msg {i}"), vec![]);
            msg.id = format!("msg_{i}");
            st.messages.push(msg);
        }
        let mut comp =
            ref_server::session::user_message(MessageSource::Compaction, "summary".into(), vec![]);
        comp.id = "msg_5".into();
        st.messages.push(comp);
        let mut m6 =
            ref_server::session::user_message(MessageSource::Human, "after compact".into(), vec![]);
        m6.id = "msg_6".into();
        st.messages.push(m6);
    }
    ref_server::ops::persist(&hub, &s);
    let conn = hello_conn(&hub);
    call(
        &hub,
        &conn,
        ref_proto::Request::Close {
            session_id: s.id.clone(),
        },
    )
    .await;

    // Reattach: Hub loads only from compaction point (seq 5..7).
    let snap = call(&hub, &conn, attach_request(&s, None)).await;
    assert_eq!(snap["snapshot"]["total_messages"], 7);
    assert_eq!(snap["snapshot"]["start_seq"], 5);
    assert_eq!(snap["snapshot"]["more_before"], true);
    assert_eq!(snap["snapshot"]["messages"].as_array().unwrap().len(), 2);
    let parsed_snap: ref_proto::SessionSnapshot =
        serde_json::from_value(snap["snapshot"].clone()).unwrap();
    assert!(parsed_snap.layout_metas.is_empty());
    assert!(
        snap["snapshot"]
            .get("layout_metas")
            .and_then(|v| v.as_array())
            .is_none_or(|a| a.is_empty())
    );

    // Range request [1, 4) reads straight from SQLite.
    let range = call(
        &hub,
        &conn,
        ref_proto::Request::Messages {
            session_id: s.id.clone(),
            before: None,
            start_seq: Some(1),
            end_seq: Some(4),
            limit: Some(10),
        },
    )
    .await;
    assert_eq!(range["start_seq"], 1);
    assert_eq!(range["end_seq"], 4);
    assert_eq!(range["more_before"], true);
    assert_eq!(
        range["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["msg_1", "msg_2", "msg_3"]
    );

    // get_image for seq 0 outside in-memory active window hits SQLite directly.
    let img = call(
        &hub,
        &conn,
        ref_proto::Request::GetImage {
            session_id: s.id.clone(),
            image_id: ref_proto::image_id("msg_0", 1, 0),
        },
    )
    .await;
    assert!(img["image"]["data"] == img_b64);

    // Undo a message before window_start_seq reloads previous window cleanly.
    let undone = call(
        &hub,
        &conn,
        ref_proto::Request::Undo {
            session_id: s.id.clone(),
            message_id: Some("msg_3".into()),
        },
    )
    .await;
    assert_eq!(undone["text"], "msg 3");
    let reloaded_live = hub.session(&s.id).unwrap();
    assert_eq!(reloaded_live.lock().window_start_seq, 0);
    assert_eq!(reloaded_live.lock().messages.len(), 3);
}

#[tokio::test]
async fn long_compacted_session_reattach_omits_layout_metas_and_pages_across_disk_and_memory() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "long-compacted-reattach");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    {
        let mut st = s.lock();
        for i in 0..30 {
            let mut msg =
                ref_server::session::user_message(MessageSource::Human, format!("msg {i}"), vec![]);
            msg.id = format!("msg_{i}");
            st.messages.push(msg);
        }
        let mut comp =
            ref_server::session::user_message(MessageSource::Compaction, "summary".into(), vec![]);
        comp.id = "msg_30".into();
        st.messages.push(comp);
        for i in 31..34 {
            let mut msg =
                ref_server::session::user_message(MessageSource::Human, format!("msg {i}"), vec![]);
            msg.id = format!("msg_{i}");
            st.messages.push(msg);
        }
    }
    ref_server::ops::persist(&hub, &s);
    let conn = hello_conn(&hub);
    call(
        &hub,
        &conn,
        ref_proto::Request::Close {
            session_id: s.id.clone(),
        },
    )
    .await;

    let snap = call(&hub, &conn, attach_request(&s, None)).await;
    assert_eq!(snap["snapshot"]["total_messages"], 34);
    assert_eq!(snap["snapshot"]["start_seq"], 30);
    assert_eq!(snap["snapshot"]["more_before"], true);
    assert_eq!(snap["snapshot"]["messages"].as_array().unwrap().len(), 4);
    let parsed_snap: ref_proto::SessionSnapshot =
        serde_json::from_value(snap["snapshot"].clone()).unwrap();
    assert!(parsed_snap.layout_metas.is_empty());
    assert!(
        snap["snapshot"]
            .get("layout_metas")
            .and_then(|v| v.as_array())
            .is_none_or(|a| a.is_empty())
    );

    // Range request [28, 33) spans disk (28..30) and in-memory active window (30..33).
    let range = call(
        &hub,
        &conn,
        ref_proto::Request::Messages {
            session_id: s.id.clone(),
            before: None,
            start_seq: Some(28),
            end_seq: Some(33),
            limit: Some(10),
        },
    )
    .await;
    assert_eq!(range["start_seq"], 28);
    assert_eq!(range["end_seq"], 33);
    assert_eq!(range["more_before"], true);
    assert_eq!(
        range["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["msg_28", "msg_29", "msg_30", "msg_31", "msg_32"]
    );
}

#[tokio::test]
async fn retry_now_wakes_retrying_session_immediately() {
    let m = mock(Arc::new(|n, _| {
        if n == 0 {
            Reply::StatusWithHeaders(
                429,
                vec![("retry-after".into(), "30".into())],
                r#"{"error":{"message":"slow down"}}"#.into(),
            )
        } else {
            Reply::Text("recovered".into())
        }
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "retry-now");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);

    // Idle session returns retried: false.
    let idle_res = call(
        &hub,
        &conn,
        ref_proto::Request::RetryNow {
            session_id: s.id.clone(),
        },
    )
    .await;
    assert_eq!(idle_res["retried"], false);

    let start = std::time::Instant::now();
    prompt(&hub, &s, "go");
    wait_session(&s, "retrying", |s| {
        matches!(s.lock().info.status, SessionStatus::Retrying { .. })
    })
    .await;

    let res = call(
        &hub,
        &conn,
        ref_proto::Request::RetryNow {
            session_id: s.id.clone(),
        },
    )
    .await;
    assert_eq!(res["retried"], true);
    wait_idle(&s).await;
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "RetryNow should skip the 30s backoff: {:?}",
        start.elapsed()
    );
    assert_eq!(last_text(&s), "recovered");
}

#[tokio::test]
async fn stash_groups_lifecycle_and_resume_reprompt() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "c1",
            "bash",
            json!({"command": "echo hi", "purpose": "test"}),
        )]),
        _ => Reply::Text("done".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.agents.get_mut(BUILD).unwrap().permission = perms(json!({ "*": "allow", "bash": "ask" }));
    let (hub, work) = hub(cfg, "stash-lifecycle");
    let empty_s = session(&hub, &work, "empty", BUILD).await;
    let perm_s = session(&hub, &work, "perm", BUILD).await;
    let conn = hello_conn(&hub);

    prompt(&hub, &perm_s, "run bash");
    wait_session(&perm_s, "waiting permission", |s| {
        s.lock().info.status == SessionStatus::WaitingPermission
    })
    .await;
    // Queue an extra prompt while waiting for permission.
    call(
        &hub,
        &conn,
        ref_proto::Request::Prompt {
            session_id: perm_s.id.clone(),
            text: "queued follow-up".into(),
            images: vec![],
        },
    )
    .await;

    let _ = conn.out.drain();
    let stashed = call(
        &hub,
        &conn,
        ref_proto::Request::StashAll {
            name: Some("Batch 1".into()),
        },
    )
    .await;
    assert!(hub.sessions().is_empty());
    let gid = stashed["group"]["id"].as_str().unwrap().to_string();
    assert_eq!(stashed["group"]["members"].as_array().unwrap().len(), 2);
    assert!(
        conn.out
            .drain()
            .iter()
            .any(|f| matches!(f, ref_proto::ServerFrame::GroupsChanged { .. }))
    );

    // Restore empty session individually -> unlocked group keeps perm_s.
    let res_empty = call(
        &hub,
        &conn,
        ref_proto::Request::RestoreGroupMember {
            group_id: gid.clone(),
            session_id: empty_s.id.clone(),
        },
    )
    .await;
    assert_eq!(res_empty["restored"], true);
    assert_eq!(res_empty["groups"].as_array().unwrap().len(), 1);
    assert_eq!(hub.session(&empty_s.id).unwrap().info().attached, 0);

    // Restore perm_s -> unlocked group becomes empty and auto-deletes; perm_s receives reprompt reminder & queue.
    let res_perm = call(
        &hub,
        &conn,
        ref_proto::Request::RestoreGroupMember {
            group_id: gid,
            session_id: perm_s.id.clone(),
        },
    )
    .await;
    assert_eq!(res_perm["restored"], true);
    assert!(res_perm["groups"].as_array().unwrap().is_empty());
    let restored_perm = hub.session(&perm_s.id).unwrap();
    wait_idle(&restored_perm).await;
    let msgs = messages(&restored_perm);
    assert!(msgs.iter().any(|m| {
        m.source == MessageSource::Reminder
            && m.raw_text().contains("waiting for user input (permission:")
    }));
    assert!(msgs.iter().any(|m| m.raw_text() == "queued follow-up"));
}

#[tokio::test]
async fn compaction_streams_deltas_exposes_retry_status_and_finishes_cleanly() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Text("first answer".into()),
        1 => Reply::StatusWithHeaders(
            429,
            vec![("retry-after".into(), "0.05".into())],
            r#"{"error":{"message":"rate limit hit"}}"#.into(),
        ),
        _ => Reply::Text("Goal: compacted summary".into()),
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "compact-stream");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "hello");
    wait_idle(&s).await;

    let conn = attached_conn(&hub, &s).await;
    ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual).unwrap();
    wait_idle(&s).await;

    let evs = events(&conn);
    let resets: Vec<_> = evs
        .iter()
        .filter(|e| matches!(e, SessionEvent::CompactionStream { reset: true, .. }))
        .collect();
    assert!(
        resets.len() >= 2,
        "expected reset on initial attempt and retry"
    );
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::CompactionStream { reset: true, model: Some(model), .. } if model == "mock/m"
    )));
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::CompactionStream { note: Some(note), .. } if note.contains("Retrying after error") && note.contains("rate limit hit")
    )));
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::Info { info } if matches!(&info.status, SessionStatus::Retrying { attempt: 1, error, .. } if error.contains("Compaction failed:") && error.contains("rate limit hit"))
    )));
    let streamed_text: String = evs
        .iter()
        .filter_map(|e| match e {
            SessionEvent::CompactionStream { text_delta, .. } => Some(text_delta.as_str()),
            _ => None,
        })
        .collect();
    assert!(streamed_text == "Goal: compacted summary");
    assert!(
        evs.iter()
            .any(|e| matches!(e, SessionEvent::CompactionStream { done: true, .. }))
    );
    let msgs = messages(&s);
    assert_eq!(msgs.last().unwrap().source, MessageSource::Compaction);
    assert!(
        msgs.last()
            .unwrap()
            .raw_text()
            .contains("Goal: compacted summary")
    );
}

#[tokio::test]
async fn compaction_retry_now_and_failure_emit_done() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Text("first answer".into()),
        1 => Reply::StatusWithHeaders(
            429,
            vec![("retry-after".into(), "30".into())],
            r#"{"error":{"message":"slow down"}}"#.into(),
        ),
        _ => Reply::Status(
            400,
            r#"{"error":{"message":"fatal compaction error"}}"#.into(),
        ),
    }))
    .await;
    let (hub, work) = hub_with(config(&m.url), "compact-retry-now", |opts| {
        opts.retry_limit = Some(2);
    });
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    prompt(&hub, &s, "hello");
    wait_idle(&s).await;

    let conn = attached_conn(&hub, &s).await;
    let start = std::time::Instant::now();
    ref_server::engine::start_custom_run(&hub, &s, ref_server::compaction::manual).unwrap();
    wait_session(&s, "compaction retrying", |s| {
        matches!(s.lock().info.status, SessionStatus::Retrying { .. })
    })
    .await;
    let res = call(
        &hub,
        &conn,
        ref_proto::Request::RetryNow {
            session_id: s.id.clone(),
        },
    )
    .await;
    assert_eq!(res["retried"], true);
    wait_idle(&s).await;
    assert!(start.elapsed() < Duration::from_secs(5));
    let evs = events(&conn);
    assert!(
        evs.iter()
            .any(|e| matches!(e, SessionEvent::CompactionStream { done: true, .. }))
    );
    assert!(evs.iter().any(|e| matches!(
        e,
        SessionEvent::Error { text } if text.contains("Compaction failed:") && text.contains("fatal compaction error")
    )));
}

#[tokio::test]
async fn set_title_normalizes_persists_allows_duplicates_and_rejects_empty() {
    let (_m, hub, work, s1) =
        run_turn(Arc::new(|_, _| Reply::Text("ok".into())), "set-title").await;
    let s2 = session(&hub, &work, "second", BUILD).await;
    let conn = attached_conn(&hub, &s1).await;
    prompt(&hub, &s1, "hello");
    wait_idle(&s1).await;
    wait_session(&s1, "initial title", |s| s.info().title == "Mock title").await;
    let _ = events(&conn);

    let res = call(
        &hub,
        &conn,
        Request::SetTitle {
            session_id: s1.id.clone(),
            title: "  Fix\n\n  parser\tbug  ".into(),
        },
    )
    .await;
    assert_eq!(res["session"]["title"], "Fix parser bug");
    assert_eq!(s1.info().title, "Fix parser bug");
    assert!(s1.lock().title_manual);
    assert!(s1.lock().title_started);
    assert!(events(&conn).iter().any(|e| matches!(
        e,
        SessionEvent::Info { info } if info.title == "Fix parser bug"
    )));
    let loaded = hub.store.load(&s1.id).unwrap();
    assert_eq!(loaded.info.title, "Fix parser bug");

    let res2 = call(
        &hub,
        &conn,
        Request::SetTitle {
            session_id: s2.id.clone(),
            title: "Fix parser bug".into(),
        },
    )
    .await;
    assert_eq!(res2["session"]["title"], "Fix parser bug");
    assert_eq!(s2.info().title, "Fix parser bug");

    let err = ref_server::api::handle(
        &hub,
        &conn,
        Request::SetTitle {
            session_id: s1.id.clone(),
            title: "  \n\t ".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.message, "Title cannot be empty.");
    assert_eq!(s1.info().title, "Fix parser bug");
}

#[tokio::test]
async fn set_title_prevents_maybe_title_and_inflight_generation_overwrite() {
    let (_m, hub, _, s_before) = run_turn(
        Arc::new(|_, _| Reply::Text("ok".into())),
        "set-title-before",
    )
    .await;
    let conn = hello_conn(&hub);
    call(
        &hub,
        &conn,
        Request::SetTitle {
            session_id: s_before.id.clone(),
            title: "Manual before prompt".into(),
        },
    )
    .await;
    prompt(&hub, &s_before, "First user prompt");
    wait_idle(&s_before).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s_before.info().title, "Manual before prompt");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let title_started = Arc::new(tokio::sync::Notify::new());
    let title_release = Arc::new(tokio::sync::Notify::new());
    let title_done = Arc::new(tokio::sync::Notify::new());
    let ts2 = title_started.clone();
    let tr2 = title_release.clone();
    let td2 = title_done.clone();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let ts = ts2.clone();
            let tr = tr2.clone();
            let td = td2.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let header_end = loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap_or(0))
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + len {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = String::from_utf8_lossy(&buf[header_end..]);
                let is_title = body.contains(ref_server::title::TITLE_PROMPT);
                let sse = if is_title {
                    ts.notify_one();
                    tr.notified().await;
                    let args = json!({"title": "Generated title"}).to_string();
                    format!(
                        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({"choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}),
                        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_title","type":"function","function":{"name":ref_server::title::TITLE_TOOL_NAME,"arguments":""}}]},"finish_reason":null}]}),
                        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":args}}]},"finish_reason":null}]}),
                        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]})
                    )
                } else {
                    format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]}),
                        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n{sse}"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
                if is_title {
                    td.notify_one();
                }
            });
        }
    });

    let (hub, work) = common::hub(config(&url), "set-title-race");
    let s_race = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);
    prompt(&hub, &s_race, "trigger title generation");
    title_started.notified().await;
    call(
        &hub,
        &conn,
        Request::SetTitle {
            session_id: s_race.id.clone(),
            title: "Manual during race".into(),
        },
    )
    .await;
    title_release.notify_one();
    title_done.notified().await;
    wait_idle(&s_race).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s_race.info().title, "Manual during race");
    assert_eq!(
        hub.store.load(&s_race.id).unwrap().info.title,
        "Manual during race"
    );
}

#[tokio::test]
async fn peer_command_accepts_peername_alias() {
    let (_m, hub, _, s) = run_turn(Arc::new(|_, _| Reply::Text("ok".into())), "peername").await;
    let conn = hello_conn(&hub);
    let cur = call(
        &hub,
        &conn,
        Request::PeerCommand {
            session_id: s.id.clone(),
            command: "peername".into(),
            args: String::new(),
        },
    )
    .await;
    assert_eq!(cur["text"], format!("Current name: \"{MAIN_SESSION}\""));

    let renamed = call(
        &hub,
        &conn,
        Request::PeerCommand {
            session_id: s.id.clone(),
            command: "peername".into(),
            args: "alpha-peer".into(),
        },
    )
    .await;
    assert_eq!(renamed["text"], "Renamed to \"alpha-peer\".");
    assert_eq!(s.info().name, "alpha-peer");

    let renamed2 = call(
        &hub,
        &conn,
        Request::PeerCommand {
            session_id: s.id.clone(),
            command: ref_proto::PEER_COMMAND_NAME.into(),
            args: "beta-peer".into(),
        },
    )
    .await;
    assert_eq!(renamed2["text"], "Renamed to \"beta-peer\".");
    assert_eq!(s.info().name, "beta-peer");
}

async fn spawn_title_capture_server(
    title_sse: String,
) -> (
    String,
    Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    Arc<tokio::sync::Notify>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Arc::default();
    let title_done = Arc::new(tokio::sync::Notify::new());
    let reqs2 = requests.clone();
    let td2 = title_done.clone();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let reqs = reqs2.clone();
            let td = td2.clone();
            let title_sse = title_sse.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let header_end = loop {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap_or(0))
                    })
                    .unwrap_or(0);
                while buf.len() < header_end + len {
                    let Ok(n) = sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body: serde_json::Value =
                    serde_json::from_slice(&buf[header_end..header_end + len]).unwrap();
                let is_title = body.to_string().contains(ref_server::title::TITLE_PROMPT);
                reqs.lock().unwrap().push(body);
                let sse = if is_title {
                    title_sse
                } else {
                    format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":null}]}),
                        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n{sse}"
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
                if is_title {
                    td.notify_one();
                }
            });
        }
    });
    (url, requests, title_done)
}

fn title_tool_sse(chatter: Option<&str>, title: &str) -> String {
    let mut chunks =
        vec![json!({"choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]})];
    if let Some(text) = chatter {
        chunks.push(json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]}));
    }
    let args = json!({"title": title}).to_string();
    chunks.push(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_title","type":"function","function":{"name":ref_server::title::TITLE_TOOL_NAME,"arguments":""}}]},"finish_reason":null}]}));
    chunks.push(json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":args}}]},"finish_reason":null}]}));
    chunks.push(json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}));
    let mut sse = String::new();
    for c in chunks {
        sse.push_str(&format!("data: {c}\n\n"));
    }
    sse.push_str("data: [DONE]\n\n");
    sse
}

#[tokio::test]
async fn title_generation_uses_set_title_tool_and_ignores_plain_text_chatter() {
    // 1. Model outputs chatter + set_title tool call -> tool title wins and request carries tool def.
    let (url1, reqs1, done1) = spawn_title_capture_server(title_tool_sse(
        Some("好的，我现在帮你起标题："),
        "Tool submitted title",
    ))
    .await;
    let (hub1, work1) = hub(config(&url1), "title-tool-ok");
    let s1 = session(&hub1, &work1, MAIN_SESSION, BUILD).await;
    prompt(&hub1, &s1, "First line of prompt\nsecond line");
    done1.notified().await;
    wait_idle(&s1).await;
    wait_session(&s1, "tool title", |s| {
        s.info().title == "Tool submitted title"
    })
    .await;

    let captured1 = reqs1.lock().unwrap().clone();
    let title_req = captured1
        .iter()
        .find(|b| b.to_string().contains(ref_server::title::TITLE_PROMPT))
        .expect("title request recorded");
    let tools = title_req["tools"].as_array().expect("title tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(
        tools[0]["function"]["name"],
        ref_server::title::TITLE_TOOL_NAME
    );
    assert_eq!(
        tools[0]["function"]["parameters"]["required"],
        json!(["title"])
    );
    assert_eq!(
        tools[0]["function"]["parameters"]["additionalProperties"],
        json!(false)
    );

    // 2. Model replies with plain-text chatter only -> original truncated prompt title is kept.
    let chatter_only_sse = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":{"role":"assistant","content":"好的，我现在帮你排查"},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]})
    );
    let (url2, _reqs2, done2) = spawn_title_capture_server(chatter_only_sse).await;
    let (hub2, work2) = hub(config(&url2), "title-text-ignored");
    let s2 = session(&hub2, &work2, MAIN_SESSION, BUILD).await;
    prompt(&hub2, &s2, "Keep this initial title\nmore details");
    done2.notified().await;
    wait_idle(&s2).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(s2.info().title, "Keep this initial title");
}

#[tokio::test]
async fn title_generation_skips_session_variant_and_agent_options_and_respects_small_model() {
    fn build_cfg(url: &str, small_model: Option<&str>) -> ref_config::Config {
        let mut cfg = config(url);
        let mut variants = std::collections::BTreeMap::new();
        variants.insert(
            "low".into(),
            json!({"reasoningEffort": "low"})
                .as_object()
                .cloned()
                .unwrap(),
        );
        variants.insert(
            "high".into(),
            json!({"reasoningEffort": "high"})
                .as_object()
                .cloned()
                .unwrap(),
        );
        if let Some(p) = cfg.providers.get_mut("mock") {
            p.models.get_mut("m").unwrap().variants = variants.clone();
            p.models.insert(
                "small".into(),
                ref_config::ModelConfig {
                    key: "small".into(),
                    id: "small".into(),
                    name: "Small".into(),
                    context: MOCK_CONTEXT,
                    variants,
                    ..Default::default()
                },
            );
        }
        cfg.model = ref_proto::ModelRef::parse("mock/m#high");
        cfg.small_model = small_model.and_then(ref_proto::ModelRef::parse);
        let build = cfg.agents.get_mut(BUILD).unwrap();
        build.temperature = Some(0.7);
        build.top_p = Some(0.95);
        build.options = json!({"reasoningEffort": "high", "agentCustom": "secret"})
            .as_object()
            .cloned()
            .unwrap();
        cfg
    }

    // Case 1: no small_model -> falls back to session model without variant or agent options.
    let (url1, reqs1, done1) =
        spawn_title_capture_server(title_tool_sse(None, "Fallback title")).await;
    let (hub1, work1) = hub(build_cfg(&url1, None), "title-no-small");
    let s1 = session(&hub1, &work1, MAIN_SESSION, BUILD).await;
    prompt(&hub1, &s1, "hello");
    done1.notified().await;
    wait_idle(&s1).await;

    let captured1 = reqs1.lock().unwrap().clone();
    let main1 = captured1
        .iter()
        .find(|b| !b.to_string().contains(ref_server::title::TITLE_PROMPT))
        .expect("main turn request");
    assert_eq!(main1["model"], "m");
    assert_eq!(main1["reasoning_effort"], "high");
    assert_eq!(main1["agentCustom"], "secret");
    assert!(main1.get("temperature").is_some());
    assert!(main1.get("top_p").is_some());

    let title1 = captured1
        .iter()
        .find(|b| b.to_string().contains(ref_server::title::TITLE_PROMPT))
        .expect("title request");
    assert_eq!(title1["model"], "m");
    assert!(title1.get("reasoning_effort").is_none(), "{title1}");
    assert!(title1.get("agentCustom").is_none(), "{title1}");
    assert!(title1.get("temperature").is_none(), "{title1}");
    assert!(title1.get("top_p").is_none(), "{title1}");

    // Case 2: small_model without #variant -> uses small model without reasoning_effort or agent options.
    let (url2, reqs2, done2) =
        spawn_title_capture_server(title_tool_sse(None, "Small plain title")).await;
    let (hub2, work2) = hub(build_cfg(&url2, Some("mock/small")), "title-small-plain");
    let s2 = session(&hub2, &work2, MAIN_SESSION, BUILD).await;
    prompt(&hub2, &s2, "hello");
    done2.notified().await;
    wait_idle(&s2).await;

    let captured2 = reqs2.lock().unwrap().clone();
    let title2 = captured2
        .iter()
        .find(|b| b.to_string().contains(ref_server::title::TITLE_PROMPT))
        .expect("title request");
    assert_eq!(title2["model"], "small");
    assert!(title2.get("reasoning_effort").is_none(), "{title2}");
    assert!(title2.get("agentCustom").is_none(), "{title2}");
    assert!(title2.get("temperature").is_none(), "{title2}");
    assert!(title2.get("top_p").is_none(), "{title2}");

    // Case 3: small_model with #low -> carries low variant reasoning_effort, still no agent options.
    let (url3, reqs3, done3) =
        spawn_title_capture_server(title_tool_sse(None, "Small low title")).await;
    let (hub3, work3) = hub(build_cfg(&url3, Some("mock/small#low")), "title-small-low");
    let s3 = session(&hub3, &work3, MAIN_SESSION, BUILD).await;
    prompt(&hub3, &s3, "hello");
    done3.notified().await;
    wait_idle(&s3).await;

    let captured3 = reqs3.lock().unwrap().clone();
    let title3 = captured3
        .iter()
        .find(|b| b.to_string().contains(ref_server::title::TITLE_PROMPT))
        .expect("title request");
    assert_eq!(title3["model"], "small");
    assert_eq!(title3["reasoning_effort"], "low");
    assert!(title3.get("agentCustom").is_none(), "{title3}");
    assert!(title3.get("temperature").is_none(), "{title3}");
    assert!(title3.get("top_p").is_none(), "{title3}");
}

#[tokio::test]
async fn run_tool_now_skips_long_delay_and_checks_call_id_and_state() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "c1",
            "bash",
            json!({"purpose": "p", "command": "echo skipped"}),
        )]),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.delay = vec![("bash".into(), 30.0)];
    let (hub, work) = hub(cfg, "run-tool-now");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);

    // Non-delayed (idle) session returns ran: false.
    let idle_res = call(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: s.id.clone(),
            call_id: None,
        },
    )
    .await;
    assert_eq!(idle_res["ran"], false);

    // Missing / non-live session returns an error.
    let missing_err = ref_server::api::handle(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: "ses_missing".into(),
            call_id: None,
        },
    )
    .await
    .unwrap_err();
    assert!(missing_err.message.contains("not live"), "{missing_err}");

    let start = std::time::Instant::now();
    prompt(&hub, &s, "go");
    wait_tool_state(&s, ToolState::Delayed).await;

    // Mismatched call_id returns ran: false and keeps the tool delayed.
    let mismatch = call(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: s.id.clone(),
            call_id: Some("wrong_call".into()),
        },
    )
    .await;
    assert_eq!(mismatch["ran"], false);
    assert!(matches!(
        &tool_parts(&s)[0],
        Part::Tool {
            state: ToolState::Delayed,
            ..
        }
    ));

    // Matching call_id skips the 30s delay immediately and completes execution.
    let matched = call(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: s.id.clone(),
            call_id: Some("c1".into()),
        },
    )
    .await;
    assert_eq!(matched["ran"], true);

    // Duplicate call returns ran: false.
    let dup = call(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: s.id.clone(),
            call_id: Some("c1".into()),
        },
    )
    .await;
    assert_eq!(dup["ran"], false);

    wait_idle(&s).await;
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "RunToolNow should skip the 30s delay: {:?}",
        start.elapsed()
    );
    assert!(matches!(
        &tool_parts(&s)[0],
        Part::Tool {
            state: ToolState::Done,
            ..
        }
    ));
    assert_eq!(last_text(&s), "ok");

    // Idle again after completion returns ran: false.
    let after = call(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: s.id.clone(),
            call_id: None,
        },
    )
    .await;
    assert_eq!(after["ran"], false);
}

#[tokio::test]
async fn run_tool_now_returns_false_after_cancel_and_supports_wildcard_call_id() {
    let m = mock(Arc::new(|n, _| match n {
        0 | 1 => Reply::Tools(vec![tool(
            "c_cancel",
            "bash",
            json!({"purpose": "p", "command": "echo hi"}),
        )]),
        _ => Reply::Text("done".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.delay = vec![("bash".into(), 30.0)];
    let (hub, work) = hub(cfg, "run-tool-now-cancel");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let conn = hello_conn(&hub);

    // 1. Cancelled tool: run_tool_now returns false immediately after abort and after idle.
    prompt(&hub, &s, "go");
    wait_tool_state(&s, ToolState::Delayed).await;
    ref_server::engine::abort(&hub, &s, true);
    let right_after_abort = call(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: s.id.clone(),
            call_id: Some("c_cancel".into()),
        },
    )
    .await;
    assert_eq!(right_after_abort["ran"], false);
    wait_idle(&s).await;
    let after_idle = call(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: s.id.clone(),
            call_id: None,
        },
    )
    .await;
    assert_eq!(after_idle["ran"], false);

    // 2. Wildcard call_id: None skips whichever delayed tool is active.
    let start = std::time::Instant::now();
    prompt(&hub, &s, "again");
    wait_tool_state(&s, ToolState::Delayed).await;
    let wildcard = call(
        &hub,
        &conn,
        Request::RunToolNow {
            session_id: s.id.clone(),
            call_id: None,
        },
    )
    .await;
    assert_eq!(wildcard["ran"], true);
    wait_idle(&s).await;
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(last_text(&s), "done");
}

#[tokio::test]
async fn peer_tool_outputs_include_structured_meta() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "peers-meta");
    let boss = session(&hub, &work, "boss", BUILD).await;
    let peer = session(&hub, &work, "peer", BUILD).await;

    // list_sessions: meta remains None.
    let ls = ref_server::peers::run(&hub, &boss, "list_sessions", &json!({})).await;
    assert!(!ls.is_error, "{}", ls.text);
    assert!(ls.meta.is_none());
    assert!(ls.text.starts_with("2 live session(s):"));

    // send_message: meta has session_id and message_id.
    let sent = ref_server::peers::run(
        &hub,
        &boss,
        "send_message",
        &json!({"to": "peer", "message": "hello peer"}),
    )
    .await;
    assert!(!sent.is_error, "{}", sent.text);
    let sent_meta = sent.meta.as_ref().expect("send_message meta");
    assert_eq!(sent_meta["session_id"], peer.id);
    let sent_msg_id = sent_meta["message_id"].as_str().unwrap().to_string();
    assert_eq!(
        sent.text,
        format!(
            "Delivered to \"peer\" ({}). Message id {sent_msg_id}.",
            peer.id
        )
    );
    wait_idle(&peer).await;
    assert!(
        messages(&peer)
            .iter()
            .any(|m| m.id == sent_msg_id && m.raw_text().contains("hello peer"))
    );

    // message_status: meta has session_id and message_id.
    let status = ref_server::peers::run(
        &hub,
        &boss,
        "message_status",
        &json!({"message_id": sent_msg_id}),
    )
    .await;
    assert!(!status.is_error, "{}", status.text);
    assert_eq!(
        status.meta,
        Some(json!({"session_id": peer.id, "message_id": sent_msg_id}))
    );
    assert_eq!(
        status.text,
        format!("Message {sent_msg_id} to \"peer\": read (the recipient has responded since).")
    );

    // create_session: meta has child session_id and Spawn message_id.
    let created = ref_server::peers::run(
        &hub,
        &boss,
        "create_session",
        &json!({"name": "worker-1", "agent": WORKER, "prompt": "task one", "must_report": false}),
    )
    .await;
    assert!(!created.is_error, "{}", created.text);
    let created_meta = created.meta.as_ref().expect("create_session meta");
    let child1_id = created_meta["session_id"].as_str().unwrap().to_string();
    let spawn_msg_id = created_meta["message_id"].as_str().unwrap().to_string();
    assert_eq!(created_meta.as_object().unwrap().len(), 2);
    assert!(created.text.starts_with(&format!(
        "Created session \"worker-1\" (id {child1_id}) with agent {WORKER}"
    )));
    let child1 = hub.session(&child1_id).unwrap();
    wait_idle(&child1).await;
    let child1_msgs = messages(&child1);
    assert_eq!(child1_msgs[0].id, spawn_msg_id);
    assert!(matches!(child1_msgs[0].source, MessageSource::Spawn { .. }));

    // read_session (live branch): meta has session_id.
    let read_live =
        ref_server::peers::run(&hub, &boss, "read_session", &json!({"session": "worker-1"})).await;
    assert!(!read_live.is_error, "{}", read_live.text);
    assert_eq!(read_live.meta, Some(json!({"session_id": child1_id})));
    assert!(read_live.text.starts_with("Session \"worker-1\":"));

    // resume_session (already-live branch, without prompt): meta has session_id only.
    let res_live_no_prompt = ref_server::peers::run(
        &hub,
        &boss,
        "resume_session",
        &json!({"session": "worker-1", "prompt": "   "}),
    )
    .await;
    assert!(!res_live_no_prompt.is_error, "{}", res_live_no_prompt.text);
    assert_eq!(
        res_live_no_prompt.meta,
        Some(json!({"session_id": child1_id}))
    );
    assert!(res_live_no_prompt.text.contains("is already live"));

    // resume_session (already-live branch, with prompt): meta has session_id and message_id.
    let res_live_prompt = ref_server::peers::run(
        &hub,
        &boss,
        "resume_session",
        &json!({"session": "worker-1", "prompt": "live follow up"}),
    )
    .await;
    assert!(!res_live_prompt.is_error, "{}", res_live_prompt.text);
    let live_prompt_meta = res_live_prompt.meta.as_ref().expect("resume live meta");
    assert_eq!(live_prompt_meta["session_id"], child1_id);
    let live_prompt_msg_id = live_prompt_meta["message_id"].as_str().unwrap().to_string();
    assert!(res_live_prompt.text.contains(&format!(
        "Delivered prompt (message id {live_prompt_msg_id})."
    )));
    wait_idle(&child1).await;
    assert!(
        messages(&child1)
            .iter()
            .any(|m| m.id == live_prompt_msg_id && m.raw_text().contains("live follow up"))
    );

    // close_session: meta has session_id.
    let closed1 = ref_server::peers::run(
        &hub,
        &boss,
        "close_session",
        &json!({"session": "worker-1"}),
    )
    .await;
    assert!(!closed1.is_error, "{}", closed1.text);
    assert_eq!(closed1.meta, Some(json!({"session_id": child1_id})));
    assert_eq!(
        closed1.text,
        format!("Closed session \"worker-1\" ({child1_id}). It remains in history.")
    );

    // read_session (history branch): meta has session_id.
    let read_hist =
        ref_server::peers::run(&hub, &boss, "read_session", &json!({"session": "worker-1"})).await;
    assert!(!read_hist.is_error, "{}", read_hist.text);
    assert_eq!(read_hist.meta, Some(json!({"session_id": child1_id})));
    assert!(read_hist.text.starts_with("Session \"worker-1\":"));

    // resume_session (history branch, without prompt): meta has session_id only.
    let res_hist_no_prompt = ref_server::peers::run(
        &hub,
        &boss,
        "resume_session",
        &json!({"session": "worker-1"}),
    )
    .await;
    assert!(!res_hist_no_prompt.is_error, "{}", res_hist_no_prompt.text);
    assert_eq!(
        res_hist_no_prompt.meta,
        Some(json!({"session_id": child1_id}))
    );
    assert!(
        res_hist_no_prompt
            .text
            .starts_with(&format!("Resumed session \"worker-1\" (id {child1_id})"))
    );

    // resume_session (history branch, with prompt): meta has session_id and message_id.
    let created2 = ref_server::peers::run(
        &hub,
        &boss,
        "create_session",
        &json!({"name": "worker-2", "agent": WORKER, "prompt": "task two", "must_report": false}),
    )
    .await;
    assert!(!created2.is_error, "{}", created2.text);
    let child2_id = created2.meta.as_ref().unwrap()["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let child2 = hub.session(&child2_id).unwrap();
    wait_idle(&child2).await;
    let closed2 =
        ref_server::peers::run(&hub, &boss, "close_session", &json!({"session": child2_id})).await;
    assert!(!closed2.is_error, "{}", closed2.text);

    let res_hist_prompt = ref_server::peers::run(
        &hub,
        &boss,
        "resume_session",
        &json!({"session": "worker-2", "prompt": "history follow up"}),
    )
    .await;
    assert!(!res_hist_prompt.is_error, "{}", res_hist_prompt.text);
    let hist_prompt_meta = res_hist_prompt.meta.as_ref().expect("resume history meta");
    assert_eq!(hist_prompt_meta["session_id"], child2_id);
    let hist_prompt_msg_id = hist_prompt_meta["message_id"].as_str().unwrap().to_string();
    assert!(
        res_hist_prompt
            .text
            .starts_with(&format!("Resumed session \"worker-2\" (id {child2_id})"))
    );
    assert!(res_hist_prompt.text.contains(&format!(
        "Delivered prompt (message id {hist_prompt_msg_id})."
    )));
    let child2_live = hub.session(&child2_id).unwrap();
    wait_idle(&child2_live).await;
    assert!(
        messages(&child2_live)
            .iter()
            .any(|m| m.id == hist_prompt_msg_id && m.raw_text().contains("history follow up"))
    );
}

#[tokio::test]
async fn resolve_sessions_checks_live_and_history_with_ambiguity_and_deletes() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "resolve-sessions");
    let conn = hello_conn(&hub);

    // Live sessions: unique name, duplicate name, and live override over same-named history.
    let live_alpha = session(&hub, &work, "live-alpha", BUILD).await;
    let live_dup1 = session(&hub, &work, "dup-live", BUILD).await;
    let live_dup2 = session(&hub, &work, "dup-live-tmp", BUILD).await;
    live_dup2.lock().info.name = "dup-live".into();
    let live_override = session(&hub, &work, "shared-name", BUILD).await;

    // Persist >205 history sessions (210 total), plus duplicate history, live-override history, and live-dup history fallback check.
    let template = session(&hub, &work, "template-hist", BUILD).await;
    let base = template.persisted();
    ref_server::ops::close_session(&hub, &template).await;

    for i in 0..210usize {
        let mut p = base.clone();
        p.info.id = format!("ses_hist_{i:03}");
        p.info.name = format!("hist-unique-{i:03}");
        p.info.created_at = i as i64;
        p.info.updated_at = i as i64;
        p.force_persist = true;
        hub.store.save(p);
    }
    for id in ["ses_hdup_1", "ses_hdup_2"] {
        let mut p = base.clone();
        p.info.id = id.into();
        p.info.name = "dup-hist".into();
        p.info.updated_at = 500;
        p.force_persist = true;
        hub.store.save(p);
    }
    {
        let mut p = base.clone();
        p.info.id = "ses_hist_shared".into();
        p.info.name = "shared-name".into();
        p.info.updated_at = 501;
        p.force_persist = true;
        hub.store.save(p);
    }
    {
        let mut p = base.clone();
        p.info.id = "ses_hist_dup_live".into();
        p.info.name = "dup-live".into();
        p.info.updated_at = 502;
        p.force_persist = true;
        hub.store.save(p);
    }
    hub.store.flush().unwrap();

    // Session that will be deleted after persisting.
    let to_delete = session(&hub, &work, "to-delete", BUILD).await;
    let to_delete_id = to_delete.id.clone();
    to_delete.lock().force_persist = true;
    ref_server::ops::close_session(&hub, &to_delete).await;
    hub.store.flush().unwrap();

    let res = call(
        &hub,
        &conn,
        Request::ResolveSessions {
            queries: vec![
                live_alpha.id.clone(),
                "  live-alpha  ".into(),
                "live-alpha".into(),
                "".into(),
                "   ".into(),
                live_dup1.id.clone(),
                "dup-live".into(),
                "ses_hist_000".into(),
                "hist-unique-000".into(),
                "HIST-UNIQUE-000".into(),
                "dup-hist".into(),
                "shared-name".into(),
                "ses_hist_shared".into(),
                to_delete_id.clone(),
                "to-delete".into(),
                "ses_never_existed".into(),
            ],
        },
    )
    .await;
    let resolved = res["resolved"].as_object().expect("resolved map");
    assert_eq!(resolved[&live_alpha.id], json!(live_alpha.id));
    assert_eq!(resolved["live-alpha"], json!(live_alpha.id));
    assert_eq!(resolved[&live_dup1.id], json!(live_dup1.id));
    // Live ambiguity must not fall back to history.
    assert!(resolved["dup-live"].is_null());
    // Oldest of >205 persisted history sessions resolves by id and unique name (exact case).
    assert_eq!(resolved["ses_hist_000"], json!("ses_hist_000"));
    assert_eq!(resolved["hist-unique-000"], json!("ses_hist_000"));
    assert!(resolved["HIST-UNIQUE-000"].is_null());
    // History ambiguity returns null.
    assert!(resolved["dup-hist"].is_null());
    // Live session wins over same-named history, while history session still resolves by id.
    assert_eq!(resolved["shared-name"], json!(live_override.id));
    assert_eq!(resolved["ses_hist_shared"], json!("ses_hist_shared"));
    // Persisted session resolves before deletion.
    assert_eq!(resolved[&to_delete_id], json!(to_delete_id));
    assert_eq!(resolved["to-delete"], json!(to_delete_id));
    assert!(resolved["ses_never_existed"].is_null());
    assert!(!resolved.contains_key(""));

    // Deleting removes it from subsequent ResolveSessions calls.
    call(
        &hub,
        &conn,
        Request::Delete {
            session_id: to_delete_id.clone(),
        },
    )
    .await;
    let after_delete = call(
        &hub,
        &conn,
        Request::ResolveSessions {
            queries: vec![to_delete_id.clone(), "to-delete".into()],
        },
    )
    .await;
    assert!(after_delete["resolved"][&to_delete_id].is_null());
    assert!(after_delete["resolved"]["to-delete"].is_null());

    // Queries are capped at 100 unique non-empty items.
    let many: Vec<String> = (0..105).map(|i| format!("ses_hist_{i:03}")).collect();
    let capped = call(&hub, &conn, Request::ResolveSessions { queries: many }).await;
    let capped_map = capped["resolved"].as_object().expect("capped resolved map");
    assert_eq!(capped_map.len(), 100);
    assert_eq!(capped_map["ses_hist_099"], json!("ses_hist_099"));
    assert!(!capped_map.contains_key("ses_hist_100"));
}
