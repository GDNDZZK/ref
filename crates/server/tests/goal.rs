mod common;

use base64::Engine as _;
use common::*;
use ref_proto::{GoalUpdate, MessageSource, Request, Role, SessionGoal, ToolState};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const PNG_1X1_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn png_bytes() -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(PNG_1X1_B64)
        .unwrap()
}

fn canonical_string(p: &Path) -> String {
    dunce::canonicalize(p)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn non_system(body: &Value) -> Vec<Value> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["role"] != "system")
        .cloned()
        .collect()
}

fn user_message_text(msg: &Value) -> String {
    match &msg["content"] {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                if item["type"] == "text" {
                    item["text"].as_str()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn has_image_url(msg: &Value, expected_mime: &str) -> bool {
    let prefix = format!("data:{expected_mime};base64,");
    msg["content"].as_array().is_some_and(|items| {
        items.iter().any(|item| {
            item["type"] == "image_url"
                && item["image_url"]["url"]
                    .as_str()
                    .is_some_and(|u| u.starts_with(&prefix))
        })
    })
}

async fn create_with_goal(
    hub: &Arc<ref_server::Hub>,
    cwd: &Path,
    name: &str,
    goal: Option<SessionGoal>,
) -> Arc<ref_server::session::Session> {
    ref_server::ops::create_session(
        hub,
        ref_server::ops::CreateOpts {
            cwd: cwd.to_string_lossy().into_owned(),
            agent: Some(BUILD.into()),
            model: None,
            name: Some(name.into()),
            unique_suffix: false,
            parent: None,
            must_report: false,
            goal,
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn goal_validation_rejects_bad_files_and_accepts_text_and_png() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "goal-validate");
    let conn = hello_conn(&hub);
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;

    let bin = work.join("blob.bin");
    std::fs::write(&bin, b"abc\0def").unwrap();
    let subdir = work.join("sub");
    std::fs::create_dir_all(&subdir).unwrap();
    let text_file = work.join("notes.customext");
    std::fs::write(&text_file, "UTF-8 text with arbitrary extension").unwrap();
    let img_file = work.join("diagram.png");
    std::fs::write(&img_file, png_bytes()).unwrap();

    for bad in ["missing.txt", "blob.bin", "sub", ""] {
        let err = ref_server::api::handle(
            &hub,
            &conn,
            Request::SetGoal {
                session_id: s.id.clone(),
                goal: Some(SessionGoal {
                    text: String::new(),
                    files: vec![bad.into()],
                }),
            },
        )
        .await;
        assert!(err.is_err(), "expected error for {bad:?}, got {err:?}");
    }

    let ok = call(
        &hub,
        &conn,
        Request::SetGoal {
            session_id: s.id.clone(),
            goal: Some(SessionGoal {
                text: "Ship feature".into(),
                files: vec!["notes.customext".into(), "diagram.png".into()],
            }),
        },
    )
    .await;
    let saved: ref_proto::SessionInfo = serde_json::from_value(ok["session"].clone()).unwrap();
    assert_eq!(
        saved.goal,
        Some(SessionGoal {
            text: "Ship feature".into(),
            files: vec![canonical_string(&text_file), canonical_string(&img_file)],
        })
    );
}

#[tokio::test]
async fn first_prompt_injects_goal_text_file_and_image_without_mutating_user_parts() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let mut cfg = config(&m.url);
    cfg.providers
        .get_mut("mock")
        .unwrap()
        .models
        .get_mut("m")
        .unwrap()
        .images = true;
    let (hub, work) = hub(cfg, "goal-inject");
    let conn = hello_conn(&hub);

    let spec = work.join("spec.md");
    std::fs::write(&spec, "Spec body line").unwrap();
    let img = work.join("ui.png");
    std::fs::write(&img, png_bytes()).unwrap();

    let created = call(
        &hub,
        &conn,
        Request::CreateSession {
            cwd: work.to_string_lossy().into_owned(),
            agent: Some(BUILD.into()),
            model: None,
            name: Some("goal-ses".into()),
            goal: Some(SessionGoal {
                text: "Goal text".into(),
                files: vec!["spec.md".into(), "ui.png".into()],
            }),
        },
    )
    .await;
    let info: ref_proto::SessionInfo = serde_json::from_value(created["session"].clone()).unwrap();
    let s = hub.session(&info.id).unwrap();

    prompt(&hub, &s, "hello");
    wait_idle(&s).await;

    let body = &m.bodies()[0];
    let first = &non_system(body)[0];
    assert_eq!(first["role"], "user");
    let text = user_message_text(first);
    assert!(text.contains("<session_goal>"), "{text}");
    assert!(text.contains("Goal text"), "{text}");
    assert!(text.contains("Spec body line"), "{text}");
    assert!(text.contains("hello"), "{text}");
    assert!(has_image_url(first, "image/png"), "{first:#?}");

    // Original user message parts stay clean; goal_context carries the injection.
    let msg = messages(&s)[0].clone();
    assert_eq!(msg.raw_text(), "hello");
    assert!(msg.goal_context.is_some());
    assert_eq!(msg.goal_context.as_ref().unwrap().images.len(), 1);

    // Stripped stubs use `<msg_id>:g:0` and resolve through Request::GetImage.
    let mut stripped = msg.clone();
    stripped.strip_image_data();
    let stub_id = stripped.goal_context.as_ref().unwrap().images[0]
        .id
        .clone()
        .expect("stub id");
    assert_eq!(stub_id, ref_proto::goal_image_id(&msg.id, 0));
    let fetched = call(
        &hub,
        &conn,
        Request::GetImage {
            session_id: s.id.clone(),
            image_id: stub_id,
        },
    )
    .await;
    assert_eq!(fetched["image"]["mime"], "image/png");
    assert_eq!(fetched["image"]["data"], PNG_1X1_B64);
}

#[tokio::test]
async fn non_vision_model_omits_goal_image() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "goal-no-vision");
    let img = work.join("ui.png");
    std::fs::write(&img, png_bytes()).unwrap();
    let s = create_with_goal(
        &hub,
        &work,
        MAIN_SESSION,
        Some(SessionGoal {
            text: "Check mockup".into(),
            files: vec!["ui.png".into()],
        }),
    )
    .await;

    prompt(&hub, &s, "check");
    wait_idle(&s).await;

    let first = &non_system(&m.bodies()[0])[0];
    let text = user_message_text(first);
    assert!(
        text.contains("[image omitted: model does not support image input]"),
        "{text}"
    );
    assert!(!has_image_url(first, "image/png"), "{first:#?}");
}

#[tokio::test]
async fn oversized_text_file_is_omitted_with_read_hint() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "goal-oversized");
    let big = work.join("big.txt");
    std::fs::write(&big, "a".repeat(65 * 1024)).unwrap();
    let s = create_with_goal(
        &hub,
        &work,
        MAIN_SESSION,
        Some(SessionGoal {
            text: String::new(),
            files: vec!["big.txt".into()],
        }),
    )
    .await;

    prompt(&hub, &s, "go");
    wait_idle(&s).await;

    let first = &non_system(&m.bodies()[0])[0];
    let text = user_message_text(first);
    assert!(text.contains("omitted=\"too_large\""), "{text}");
    assert!(text.contains("read"), "{text}");
}

#[tokio::test]
async fn compaction_rereads_goal_file_fresh_from_disk() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Text("ack1".into()),
        1 => Reply::Tools(vec![tool(
            "c1",
            "compact_context",
            json!({"purpose": "Compact", "summary": "Summary S"}),
        )]),
        _ => Reply::Text("after".into()),
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "goal-refresh");
    let plan = work.join("plan.md");
    std::fs::write(&plan, "version one").unwrap();
    let s = create_with_goal(
        &hub,
        &work,
        MAIN_SESSION,
        Some(SessionGoal {
            text: "Follow plan".into(),
            files: vec!["plan.md".into()],
        }),
    )
    .await;

    prompt(&hub, &s, "turn1");
    wait_idle(&s).await;
    let first_text = user_message_text(&non_system(&m.bodies()[0])[0]);
    assert!(first_text.contains("version one"), "{first_text}");

    std::fs::write(&plan, "version two").unwrap();
    prompt(&hub, &s, "compact now");
    wait_idle(&s).await;

    let after_compact = non_system(&m.bodies()[2]);
    let summary_text = user_message_text(&after_compact[0]);
    assert!(summary_text.contains("version two"), "{summary_text}");
    assert!(!summary_text.contains("version one"), "{summary_text}");
}

#[tokio::test]
async fn goal_tool_actions_and_mid_epoch_note() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "g1",
            "goal",
            json!({"purpose": "Check", "action": "get"}),
        )]),
        1 => Reply::Tools(vec![tool(
            "g2",
            "goal",
            json!({
                "purpose": "Set goal",
                "action": "set",
                "text": "Ship it",
                "files": ["a.txt"]
            }),
        )]),
        2 => Reply::Tools(vec![tool(
            "g3",
            "goal",
            json!({
                "purpose": "Add file",
                "action": "add_files",
                "files": ["b.txt"]
            }),
        )]),
        3 => Reply::Tools(vec![tool(
            "g4",
            "goal",
            json!({
                "purpose": "Remove file",
                "action": "remove_files",
                "files": ["a.txt"]
            }),
        )]),
        4 => Reply::Tools(vec![tool(
            "g5",
            "goal",
            json!({"purpose": "Clear goal", "action": "clear"}),
        )]),
        _ => Reply::Text("done".into()),
    }))
    .await;
    let (hub, work) = hub(config(&m.url), "goal-tool");
    let a = work.join("a.txt");
    let b = work.join("b.txt");
    std::fs::write(&a, "alpha").unwrap();
    std::fs::write(&b, "beta").unwrap();
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;

    prompt(&hub, &s, "start");
    wait_idle(&s).await;

    let tools = tool_parts(&s);
    assert_eq!(tools.len(), 5);
    let outputs: Vec<String> = tools
        .iter()
        .map(|p| match p {
            ref_proto::Part::Tool {
                state: ToolState::Done,
                output: Some(o),
                ..
            } => o.clone(),
            other => panic!("unexpected tool part: {other:?}"),
        })
        .collect();
    assert_eq!(outputs[0], "Goal: (none)");
    assert!(outputs[1].contains("Ship it"), "{}", outputs[1]);
    assert!(
        outputs[1].contains("already underway") && outputs[1].contains("after the next compaction"),
        "{}",
        outputs[1]
    );
    assert!(outputs[2].contains(&canonical_string(&a)), "{}", outputs[2]);
    assert!(outputs[2].contains(&canonical_string(&b)), "{}", outputs[2]);
    assert!(
        !outputs[3].contains(&canonical_string(&a)),
        "{}",
        outputs[3]
    );
    assert!(outputs[3].contains(&canonical_string(&b)), "{}", outputs[3]);
    assert!(outputs[4].starts_with("Goal cleared."), "{}", outputs[4]);
    assert_eq!(s.info().goal, None);

    // Mid-epoch goal updates must not retroactively inject into epoch 1's user message.
    let msgs = messages(&s);
    assert_eq!(msgs[0].role, Role::User);
    assert_eq!(msgs[0].source, MessageSource::Human);
    assert!(msgs[0].goal_context.is_none());
}

#[tokio::test]
async fn create_and_resume_session_resolve_goal_files_against_caller_cwd_scheme_b() {
    let spawned = Arc::new(AtomicBool::new(false));
    let resumed = Arc::new(AtomicBool::new(false));
    let spawned_cb = spawned.clone();
    let resumed_cb = resumed.clone();
    let child_dir_holder: Arc<std::sync::Mutex<String>> = Arc::default();
    let child_dir_cb = child_dir_holder.clone();
    let child_id_holder: Arc<std::sync::Mutex<String>> = Arc::default();
    let child_id_cb = child_id_holder.clone();

    let m = mock(Arc::new(move |_, body| {
        let has_user_text = |needle: &str| {
            body["messages"].as_array().is_some_and(|ms| {
                ms.iter()
                    .any(|m| m["role"] == "user" && user_message_text(m).contains(needle))
            })
        };
        if has_user_text("do child task") {
            return Reply::Text("child done".into());
        }
        if has_user_text("resume child now") {
            if !resumed_cb.swap(true, Ordering::SeqCst) {
                let target = child_id_cb.lock().unwrap().clone();
                return Reply::Tools(vec![tool(
                    "r1",
                    "resume_session",
                    json!({
                        "purpose": "Resume worker with updated goal",
                        "session": target,
                        "goal_text": "Resumed goal",
                        "goal_files": ["resume_spec.txt"]
                    }),
                )]);
            }
            return Reply::Text("parent resumed".into());
        }
        if !spawned_cb.swap(true, Ordering::SeqCst) {
            let child_cwd = child_dir_cb.lock().unwrap().clone();
            return Reply::Tools(vec![tool(
                "s1",
                "create_session",
                json!({
                    "purpose": "Spawn worker with goal",
                    "name": "worker1",
                    "agent": WORKER,
                    "cwd": child_cwd,
                    "prompt": "do child task",
                    "must_report": false,
                    "goal_text": "Child goal",
                    "goal_files": ["parent_spec.txt"]
                }),
            )]);
        }
        Reply::Text("parent spawned".into())
    }))
    .await;

    let (hub, work) = hub(config(&m.url), "goal-scheme-b");
    let parent_dir = work.join("parent");
    let child_dir = work.join("child");
    std::fs::create_dir_all(&parent_dir).unwrap();
    std::fs::create_dir_all(&child_dir).unwrap();
    let parent_spec = parent_dir.join("parent_spec.txt");
    let resume_spec = parent_dir.join("resume_spec.txt");
    std::fs::write(&parent_spec, "from parent spec").unwrap();
    std::fs::write(&resume_spec, "from resume spec").unwrap();
    *child_dir_holder.lock().unwrap() = child_dir.to_string_lossy().into_owned();

    let parent = session(&hub, &parent_dir, MAIN_SESSION, BUILD).await;
    prompt(&hub, &parent, "spawn worker");
    wait_idle(&parent).await;

    wait_until("child session created", TIMEOUT, || {
        hub.infos().iter().any(|i| i.id != parent.id)
    })
    .await;
    let child_id = hub
        .infos()
        .into_iter()
        .find(|i| i.id != parent.id)
        .unwrap()
        .id;
    *child_id_holder.lock().unwrap() = child_id.clone();
    let child = hub.session(&child_id).unwrap();
    wait_idle(&child).await;

    assert_eq!(
        child.info().goal,
        Some(SessionGoal {
            text: "Child goal".into(),
            files: vec![canonical_string(&parent_spec)],
        })
    );
    let child_body = m
        .bodies()
        .into_iter()
        .find(|b| {
            non_system(b)
                .iter()
                .any(|m| m["role"] == "user" && user_message_text(m).contains("do child task"))
        })
        .expect("child request body");
    let child_text = user_message_text(&non_system(&child_body)[0]);
    assert!(child_text.contains("Child goal"), "{child_text}");
    assert!(child_text.contains("from parent spec"), "{child_text}");

    let conn = hello_conn(&hub);
    call(
        &hub,
        &conn,
        Request::Close {
            session_id: child_id.clone(),
        },
    )
    .await;
    wait_until("child closed", TIMEOUT, || hub.session(&child_id).is_none()).await;

    prompt(&hub, &parent, "resume child now");
    wait_idle(&parent).await;

    let resumed_child = hub.session(&child_id).expect("child resumed");
    assert_eq!(
        resumed_child.info().goal,
        Some(SessionGoal {
            text: "Resumed goal".into(),
            files: vec![canonical_string(&resume_spec)],
        })
    );
}

#[tokio::test]
async fn attach_partial_goal_update_and_observer_readonly_rejection() {
    let m = mock(Arc::new(|_, _| Reply::Text("ok".into()))).await;
    let (hub, work) = hub(config(&m.url), "goal-attach-observer");
    let a = work.join("a.txt");
    let b = work.join("b.txt");
    std::fs::write(&a, "alpha").unwrap();
    std::fs::write(&b, "beta").unwrap();

    let s = create_with_goal(
        &hub,
        &work,
        MAIN_SESSION,
        Some(SessionGoal {
            text: "keep text".into(),
            files: vec!["a.txt".into()],
        }),
    )
    .await;

    let conn = hello_conn(&hub);
    let snap = call(
        &hub,
        &conn,
        Request::Attach {
            session_id: s.id.clone(),
            foreground: true,
            limit: None,
            goal: Some(GoalUpdate {
                text: None,
                files: Some(vec!["b.txt".into()]),
            }),
        },
    )
    .await;
    let snapshot: ref_proto::SessionSnapshot =
        serde_json::from_value(snap["snapshot"].clone()).unwrap();
    let expected = Some(SessionGoal {
        text: "keep text".into(),
        files: vec![canonical_string(&b)],
    });
    assert_eq!(snapshot.info.goal, expected);
    hub.store.flush().unwrap();
    assert_eq!(hub.store.load(&s.id).unwrap().info.goal, expected);

    let observer = hello_conn(&hub);
    observer.lock().readonly = true;
    call(
        &hub,
        &observer,
        Request::Attach {
            session_id: s.id.clone(),
            foreground: false,
            limit: None,
            goal: None,
        },
    )
    .await;

    let err_attach = ref_server::api::handle(
        &hub,
        &observer,
        Request::Attach {
            session_id: s.id.clone(),
            foreground: false,
            limit: None,
            goal: Some(GoalUpdate {
                text: Some("nope".into()),
                files: None,
            }),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err_attach.code, Some(ref_proto::ERR_READ_ONLY));

    let err_set = ref_server::api::handle(
        &hub,
        &observer,
        Request::SetGoal {
            session_id: s.id.clone(),
            goal: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err_set.code, Some(ref_proto::ERR_READ_ONLY));
}

#[tokio::test]
async fn goal_tool_respects_read_permissions_and_allows_user_set_and_deleted_keep() {
    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "g1",
            "goal",
            json!({
                "purpose": "Try denied file",
                "action": "set",
                "files": ["secret.txt"]
            }),
        )]),
        1 => Reply::Tools(vec![tool(
            "g2",
            "goal",
            json!({
                "purpose": "Try ask file",
                "action": "add_files",
                "files": ["protected.txt"]
            }),
        )]),
        2 => Reply::Tools(vec![tool(
            "g3",
            "goal",
            json!({
                "purpose": "Bind allowed file",
                "action": "set",
                "files": ["public.txt"]
            }),
        )]),
        _ => Reply::Text("done".into()),
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.permission = perms(json!({
        "read": {
            "*": "allow",
            "secret.txt": "deny",
            "protected.txt": "ask"
        }
    }));
    let (hub, work) = hub(cfg, "goal-perms");
    let secret = work.join("secret.txt");
    let protected = work.join("protected.txt");
    let public = work.join("public.txt");
    std::fs::write(&secret, "top secret").unwrap();
    std::fs::write(&protected, "needs approval").unwrap();
    std::fs::write(&public, "open notes").unwrap();
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;

    prompt(&hub, &s, "bind files");
    wait_idle(&s).await;

    let tools = tool_parts(&s);
    assert_eq!(tools.len(), 3);
    match &tools[0] {
        ref_proto::Part::Tool {
            state: ToolState::Error,
            output: Some(o),
            ..
        } => assert!(o.contains("permission denied"), "{o}"),
        other => panic!("expected denied error for secret.txt, got {other:?}"),
    }
    match &tools[1] {
        ref_proto::Part::Tool {
            state: ToolState::Error,
            output: Some(o),
            ..
        } => assert!(o.contains("ask"), "{o}"),
        other => panic!("expected ask error for protected.txt, got {other:?}"),
    }
    match &tools[2] {
        ref_proto::Part::Tool {
            state: ToolState::Done,
            ..
        } => {}
        other => panic!("expected ok for public.txt, got {other:?}"),
    }
    assert_eq!(
        s.info().goal,
        Some(SessionGoal {
            text: String::new(),
            files: vec![canonical_string(&public)],
        })
    );

    // User SetGoal can bind secret.txt and later update text even after deletion.
    let conn = hello_conn(&hub);
    call(
        &hub,
        &conn,
        Request::SetGoal {
            session_id: s.id.clone(),
            goal: Some(SessionGoal {
                text: "v1".into(),
                files: vec!["secret.txt".into()],
            }),
        },
    )
    .await;
    let secret_canonical = canonical_string(&secret);
    std::fs::remove_file(&secret).unwrap();
    let updated = call(
        &hub,
        &conn,
        Request::SetGoal {
            session_id: s.id.clone(),
            goal: Some(SessionGoal {
                text: "v2".into(),
                files: vec![secret_canonical],
            }),
        },
    )
    .await;
    let info: ref_proto::SessionInfo = serde_json::from_value(updated["session"].clone()).unwrap();
    assert_eq!(info.goal.as_ref().unwrap().text, "v2");
}
