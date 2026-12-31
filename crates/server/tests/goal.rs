mod common;

use base64::Engine as _;
use common::*;
use ref_proto::{
    GoalFileContent, GoalUpdate, MessageSource, Part, Request, Role, SessionGoal, ToolState,
};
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

fn hold_goal_queue(
    hub: &Arc<ref_server::Hub>,
    s: &Arc<ref_server::session::Session>,
) -> tokio::sync::oneshot::Sender<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let started = ref_server::engine::start_custom_run(hub, s, |_, _, _| async move {
        let _ = rx.await;
    });
    assert!(started.is_ok());
    tx
}

async fn seed_goal_history(
    hub: &Arc<ref_server::Hub>,
    work: &Path,
    name: &str,
) -> (String, tokio::sync::oneshot::Sender<()>) {
    let goal = SessionGoal {
        text: "single-injection".into(),
        files: vec![],
    };
    let s = create_with_goal(hub, work, name, Some(goal)).await;
    s.lock().title_started = true;
    let release = hold_goal_queue(hub, &s);
    let conn = hello_conn(hub);
    let mut png = std::io::Cursor::new(Vec::new());
    let image = image::DynamicImage::new_rgb8(4, 4);
    assert!(image.write_to(&mut png, image::ImageFormat::Png).is_ok());
    let bytes = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    for (text, images) in [
        (
            "frozen",
            vec![ref_proto::ImageData::new("image/png", bytes)],
        ),
        ("old-text", vec![]),
    ] {
        let req = Request::Prompt {
            session_id: s.id.clone(),
            text: text.into(),
            images,
        };
        assert!(call(hub, &conn, req).await["queued"] == Value::Bool(true));
    }
    let Ok(saved) = hub.store.load(&s.id) else {
        panic!("seed load");
    };
    assert!(saved.messages.len() == 2);
    assert!(saved.messages.iter().all(|m| m.goal_context.is_none()));
    assert!(saved.messages[0].prompt_images()[0].image.id.is_some());
    (s.id.clone(), release)
}

#[tokio::test]
async fn text_only_goal_targets_only_fresh_text_once() {
    use ref_proto::SessionEvent;
    use ref_server::{Hub, ops};

    let m = mock(Arc::new(|n, _| match n {
        0 => Reply::Status(429, "retry".into()),
        1 => Reply::Tools(vec![tool(
            "c",
            "context_window",
            json!({"purpose":"check"}),
        )]),
        _ => Reply::Text("ok".into()),
    }))
    .await;
    let cfg = config(&m.url);
    let (initial, work) = hub(cfg.clone(), "goal-text-only");
    let data = initial.opts.data_dir.clone();
    let root = work.parent().expect("work root");
    let (sid, first) = seed_goal_history(&initial, &work, "with-new").await;
    let (other, second) = seed_goal_history(&initial, &work, "without-new").await;
    initial.shutdown.cancel();
    assert!(first.send(()).is_ok() && second.send(()).is_ok());
    wait_idle(&initial.session(&sid).expect("seed session")).await;
    wait_idle(&initial.session(&other).expect("control session")).await;
    assert!(initial.store.close().is_ok());
    drop(initial);

    let Ok(lease) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(data.join(".attachments.lock"))
    else {
        panic!("lease open");
    };
    assert!(lease.try_lock().is_ok());
    let hub = Hub::new(hub_options(cfg.clone(), root));
    let Ok(s) = ops::get_or_load(&hub, &sid).await else {
        panic!("text-only load");
    };
    drop(lease);
    s.lock().title_started = true;
    let conn = hello_conn(&hub);
    call(&hub, &conn, attach_request(&s, None)).await;
    let release = hold_goal_queue(&hub, &s);
    let send = |text: &str| Request::Prompt {
        session_id: sid.clone(),
        text: text.into(),
        images: vec![],
    };
    let withdrawn = call(&hub, &conn, send("withdraw")).await;
    let remove = Request::RemoveQueued {
        session_id: sid.clone(),
        message_id: withdrawn["message_id"]
            .as_str()
            .expect("withdraw id")
            .into(),
    };
    assert!(call(&hub, &conn, remove).await["removed"] == Value::Bool(true));
    let accepted = call(&hub, &conn, send("first-new")).await;
    let queued = call(&hub, &conn, send("second-new")).await;
    assert!(queued["queued"] == Value::Bool(true));
    let original = s.lock().queue[0].clone();
    assert!(original.goal_context.is_none() && accepted["message_id"] == original.id);
    assert!(release.send(()).is_ok());
    wait_idle(&s).await;
    assert!(last_text(&s) == "ok" && m.count() == 3);
    let check = |history: &[ref_proto::Message]| {
        let count = history
            .iter()
            .filter(|msg| msg.goal_context.is_some())
            .count();
        assert_eq!(count, 1);
        let fresh = &history[2];
        assert!(fresh.goal_context.is_some() && fresh.id == original.id);
        assert!(fresh.time == original.time && fresh.raw_text() == "first-new");
        assert!(json!(fresh.parts) == json!(original.parts));
        assert!(history[0].raw_text() == "frozen" && history[1].raw_text() == "old-text");
        assert!(history[3].raw_text() == "second-new");
    };
    check(&messages(&s));
    assert!(messages(&s)[0].prompt_images()[0].image.id.is_none());
    let injected = events(&conn).into_iter().filter_map(|event| match event {
        SessionEvent::Message { message } if message.goal_context.is_some() => Some(message.id),
        _ => None,
    });
    assert!(injected.eq([original.id.as_str()]));
    for body in m.bodies() {
        let text = non_system(&body)
            .iter()
            .map(user_message_text)
            .collect::<String>();
        assert!(text.matches("single-injection").count() == 1);
        assert!(text.contains("[image unavailable]"));
        assert!(!text.contains("withdraw"));
        let (old, goal, fresh) = (
            text.find("old-text").expect("old"),
            text.find("single-injection").expect("goal"),
            text.find("first-new").expect("new"),
        );
        assert!(old < goal && goal < fresh);
    }
    call(&hub, &conn, send("later")).await;
    wait_idle(&s).await;
    check(&messages(&s));

    // General submission isn't proof of a new RPC prompt, even with Human source.
    let Ok(control) = ops::get_or_load(&hub, &other).await else {
        panic!("control load");
    };
    control.lock().title_started = true;
    prompt(&hub, &control, "replay");
    wait_idle(&control).await;
    assert!(
        messages(&control)
            .iter()
            .all(|msg| msg.goal_context.is_none())
    );
    assert!(last_text(&control) == "ok");
    ops::close_session(&hub, &s).await;
    assert!(hub.session(&sid).is_none());
    assert!(hub.store.close().is_ok());
    drop(hub);

    let reopened = Hub::new(hub_options(cfg, root));
    let Ok(saved) = reopened.store.load(&sid) else {
        panic!("shared reload");
    };
    check(&saved.messages);
    assert!(saved.messages[0].prompt_images()[0].image.id.is_some());
    assert!(reopened.store.close().is_ok());
    assert!(std::fs::remove_dir_all(root).is_ok());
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
    assert!(first["role"] == "user");
    let text = user_message_text(first);
    assert!(text.contains("<session_goal>"));
    assert!(text.contains("Goal text"));
    assert!(text.contains("Spec body line"));
    assert!(text.contains("hello"));
    assert!(has_image_url(first, "image/png"));

    // Original user message parts stay clean; goal_context carries the injection.
    let msg = messages(&s)[0].clone();
    assert!(msg.raw_text() == "hello");
    assert!(msg.goal_context.is_some());
    assert_eq!(msg.goal_context.as_ref().unwrap().images.len(), 1);

    // Stripped stubs use `<msg_id>:g:0` and resolve through Request::GetImage.
    let mut stripped = msg.clone();
    stripped.strip_image_data();
    let stub_id = stripped.goal_context.as_ref().unwrap().images[0]
        .id
        .clone()
        .expect("stub id");
    assert!(stub_id == ref_proto::goal_image_id(&msg.id, 0));
    let fetched = call(
        &hub,
        &conn,
        Request::GetImage {
            session_id: s.id.clone(),
            image_id: stub_id,
        },
    )
    .await;
    assert!(fetched["image"]["mime"] == "image/png");
    assert!(fetched["image"]["data"] == PNG_1X1_B64);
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
    assert!(text.contains("[image omitted: model does not support image input]"));
    assert!(!has_image_url(first, "image/png"));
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
    assert!(text.contains("omitted=\"too_large\""));
    assert!(text.contains("read"));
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
    assert!(first_text.contains("version one"));

    std::fs::write(&plan, "version two").unwrap();
    prompt(&hub, &s, "compact now");
    wait_idle(&s).await;

    let after_compact = non_system(&m.bodies()[2]);
    let summary_text = user_message_text(&after_compact[0]);
    assert!(summary_text.contains("version two"));
    assert!(!summary_text.contains("version one"));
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

struct SpawnFixture {
    _mock: Mock,
    hub: Arc<ref_server::Hub>,
    work: std::path::PathBuf,
    parent: Arc<ref_server::session::Session>,
    msg_id: String,
    call_id: String,
}

fn find_tool_call(
    s: &Arc<ref_server::session::Session>,
    target_call_id: &str,
) -> (String, String, ToolState, Option<Value>) {
    for msg in messages(s) {
        for part in msg.parts {
            let Part::Tool {
                call_id,
                state,
                meta,
                ..
            } = part
            else {
                continue;
            };
            if call_id == target_call_id {
                return (msg.id, call_id, state, meta);
            }
        }
    }
    panic!("tool call {target_call_id} not found");
}

async fn spawn_with_goal_files(tag: &str, file_specs: Vec<(&str, Vec<u8>)>) -> SpawnFixture {
    let spawned = Arc::new(AtomicBool::new(false));
    let spawned_cb = spawned.clone();
    let child_dir_holder: Arc<std::sync::Mutex<String>> = Arc::default();
    let child_dir_cb = child_dir_holder.clone();
    let names: Vec<String> = file_specs.iter().map(|(n, _)| (*n).to_string()).collect();
    let names_cb = names.clone();

    let m = mock(Arc::new(move |_, body| {
        let is_child = body["messages"].as_array().is_some_and(|ms| {
            ms.iter()
                .any(|m| m["role"] == "user" && user_message_text(m).contains("do child task"))
        });
        if is_child {
            return Reply::Text("child done".into());
        }
        if !spawned_cb.swap(true, Ordering::SeqCst) {
            let child_cwd = child_dir_cb.lock().unwrap().clone();
            return Reply::Tools(vec![tool(
                "s1",
                "create_session",
                json!({
                    "purpose": "Spawn worker with goal files",
                    "name": "worker1",
                    "agent": WORKER,
                    "cwd": child_cwd,
                    "prompt": "do child task",
                    "must_report": false,
                    "goal_files": names_cb
                }),
            )]);
        }
        Reply::Text("parent spawned".into())
    }))
    .await;

    let (hub, work) = hub(config(&m.url), tag);
    let parent_dir = work.join("parent");
    let child_dir = work.join("child");
    std::fs::create_dir_all(&parent_dir).unwrap();
    std::fs::create_dir_all(&child_dir).unwrap();
    for (name, bytes) in file_specs {
        std::fs::write(parent_dir.join(name), bytes).unwrap();
    }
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
    let child = hub.session(&child_id).unwrap();
    wait_idle(&child).await;

    let (msg_id, call_id, state, _) = find_tool_call(&parent, "s1");
    assert_eq!(state, ToolState::Done);
    SpawnFixture {
        _mock: m,
        hub,
        work,
        parent,
        msg_id,
        call_id,
    }
}

#[tokio::test]
async fn create_and_resume_session_record_resolved_goal_files_in_meta() {
    let step = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let step_cb = step.clone();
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
        let target = child_id_cb.lock().unwrap().clone();
        let cur = step_cb.load(Ordering::SeqCst);
        if has_user_text("step spawn") && cur == 0 {
            step_cb.store(1, Ordering::SeqCst);
            let child_cwd = child_dir_cb.lock().unwrap().clone();
            return Reply::Tools(vec![tool(
                "c1",
                "create_session",
                json!({
                    "purpose": "Spawn worker with goal file",
                    "name": "worker1",
                    "agent": WORKER,
                    "cwd": child_cwd,
                    "prompt": "do child task",
                    "must_report": false,
                    "goal_files": ["parent_spec.txt"]
                }),
            )]);
        }
        if has_user_text("step resume files") && cur == 1 {
            step_cb.store(2, Ordering::SeqCst);
            return Reply::Tools(vec![tool(
                "r_files",
                "resume_session",
                json!({
                    "purpose": "Resume worker with new file",
                    "session": target,
                    "goal_files": ["resume_spec.txt"]
                }),
            )]);
        }
        if has_user_text("step resume text") && cur == 2 {
            step_cb.store(3, Ordering::SeqCst);
            return Reply::Tools(vec![tool(
                "r_text",
                "resume_session",
                json!({
                    "purpose": "Resume worker with text only",
                    "session": target,
                    "goal_text": "Only text"
                }),
            )]);
        }
        if has_user_text("step resume empty") && cur == 3 {
            step_cb.store(4, Ordering::SeqCst);
            return Reply::Tools(vec![tool(
                "r_empty",
                "resume_session",
                json!({
                    "purpose": "Resume worker clearing files",
                    "session": target,
                    "goal_files": []
                }),
            )]);
        }
        Reply::Text("ok".into())
    }))
    .await;

    let (hub, work) = hub(config(&m.url), "goal-meta-records");
    let parent_dir = work.join("parent");
    let child_dir = work.join("child");
    std::fs::create_dir_all(&parent_dir).unwrap();
    std::fs::create_dir_all(&child_dir).unwrap();
    let parent_spec = parent_dir.join("parent_spec.txt");
    let resume_spec = parent_dir.join("resume_spec.txt");
    std::fs::write(&parent_spec, "from parent").unwrap();
    std::fs::write(&resume_spec, "from resume").unwrap();
    *child_dir_holder.lock().unwrap() = child_dir.to_string_lossy().into_owned();

    let parent = session(&hub, &parent_dir, MAIN_SESSION, BUILD).await;
    prompt(&hub, &parent, "step spawn");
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
    *child_id_holder.lock().unwrap() = child_id;

    prompt(&hub, &parent, "step resume files");
    wait_idle(&parent).await;
    prompt(&hub, &parent, "step resume text");
    wait_idle(&parent).await;
    prompt(&hub, &parent, "step resume empty");
    wait_idle(&parent).await;

    let (_, _, c_state, c_meta) = find_tool_call(&parent, "c1");
    assert_eq!(c_state, ToolState::Done);
    assert_eq!(
        c_meta.unwrap()["goal_files"],
        json!([canonical_string(&parent_spec)])
    );

    let (_, _, rf_state, rf_meta) = find_tool_call(&parent, "r_files");
    assert_eq!(rf_state, ToolState::Done);
    assert_eq!(
        rf_meta.unwrap()["goal_files"],
        json!([canonical_string(&resume_spec)])
    );

    let (_, _, rt_state, rt_meta) = find_tool_call(&parent, "r_text");
    assert_eq!(rt_state, ToolState::Done);
    assert!(rt_meta.unwrap().get("goal_files").is_none());

    let (_, _, re_state, re_meta) = find_tool_call(&parent, "r_empty");
    assert_eq!(re_state, ToolState::Done);
    assert_eq!(re_meta.unwrap()["goal_files"], json!([]));
}

#[tokio::test]
async fn get_goal_file_reads_bound_text_and_image() {
    let md_body = "# Spec\n\nPreview body.\n";
    let png = png_bytes();
    let fx = spawn_with_goal_files(
        "goal-preview-ok",
        vec![
            ("spec.md", md_body.as_bytes().to_vec()),
            ("pic.png", png.clone()),
        ],
    )
    .await;
    let spec_path = canonical_string(&fx.work.join("parent").join("spec.md"));
    let pic_path = canonical_string(&fx.work.join("parent").join("pic.png"));
    let conn = hello_conn(&fx.hub);

    let text_res = call(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id.clone(),
            call_id: fx.call_id.clone(),
            path: spec_path.clone(),
        },
    )
    .await;
    let text_file: GoalFileContent = serde_json::from_value(text_res["file"].clone()).unwrap();
    assert_eq!(
        text_file,
        GoalFileContent::Text {
            path: spec_path,
            bytes: md_body.len() as u64,
            text: md_body.into(),
        }
    );

    let img_res = call(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id,
            call_id: fx.call_id,
            path: pic_path.clone(),
        },
    )
    .await;
    let img_file: GoalFileContent = serde_json::from_value(img_res["file"].clone()).unwrap();
    match img_file {
        GoalFileContent::Image { path, bytes, image } => {
            assert_eq!(path, pic_path);
            assert_eq!(bytes, png.len() as u64);
            assert_eq!(image.mime, "image/png");
            assert_eq!(image.data, PNG_1X1_B64);
            assert_eq!(image.id, None);
            assert_eq!(image.size, Some(png.len() as u64));
        }
        GoalFileContent::Text { .. } => panic!("expected image content"),
    }
}

#[tokio::test]
async fn get_goal_file_rejects_unbound_paths_and_unknown_calls() {
    let fx = spawn_with_goal_files("goal-preview-reject", vec![("bound.md", b"ok".to_vec())]).await;
    let sibling = fx.work.join("parent").join("other.md");
    std::fs::write(&sibling, "not bound").unwrap();
    let sibling_path = canonical_string(&sibling);
    let bound_path = canonical_string(&fx.work.join("parent").join("bound.md"));
    let conn = hello_conn(&fx.hub);

    for bad_path in [sibling_path, "/etc/hosts".to_string()] {
        let err = ref_server::api::handle(
            &fx.hub,
            &conn,
            Request::GetGoalFile {
                session_id: fx.parent.id.clone(),
                message_id: fx.msg_id.clone(),
                call_id: fx.call_id.clone(),
                path: bad_path.clone(),
            },
        )
        .await
        .unwrap_err();
        assert!(
            err.message.contains("not a goal file"),
            "unexpected error for {bad_path}: {}",
            err.message
        );
    }

    let bad_call = ref_server::api::handle(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id.clone(),
            call_id: "missing_call".into(),
            path: bound_path.clone(),
        },
    )
    .await
    .unwrap_err();
    assert!(
        bad_call.message.contains("Tool call not found"),
        "{}",
        bad_call.message
    );

    let bad_msg = ref_server::api::handle(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: "msg_missing".into(),
            call_id: fx.call_id,
            path: bound_path,
        },
    )
    .await
    .unwrap_err();
    assert!(
        bad_msg.message.contains("Tool call not found"),
        "{}",
        bad_msg.message
    );

    // A failed create_session tool call (state == Error) must not authorize preview.
    let err_m = mock(Arc::new(|n, _| match n {
        0 => Reply::Tools(vec![tool(
            "bad_spawn",
            "create_session",
            json!({
                "purpose": "Attempt spawn with missing goal file",
                "name": "badworker",
                "agent": WORKER,
                "prompt": "hi",
                "goal_files": ["does_not_exist.md"]
            }),
        )]),
        _ => Reply::Text("done".into()),
    }))
    .await;
    let (err_hub, err_work) = hub(config(&err_m.url), "goal-preview-err-state");
    let err_parent = session(&err_hub, &err_work, MAIN_SESSION, BUILD).await;
    prompt(&err_hub, &err_parent, "go");
    wait_idle(&err_parent).await;
    let (err_msg_id, err_call_id, err_state, _) = find_tool_call(&err_parent, "bad_spawn");
    assert_eq!(err_state, ToolState::Error);
    let err_conn = hello_conn(&err_hub);
    let not_done = ref_server::api::handle(
        &err_hub,
        &err_conn,
        Request::GetGoalFile {
            session_id: err_parent.id.clone(),
            message_id: err_msg_id,
            call_id: err_call_id,
            path: err_work
                .join("does_not_exist.md")
                .to_string_lossy()
                .into_owned(),
        },
    )
    .await
    .unwrap_err();
    assert!(
        not_done.message.contains("not a goal file"),
        "{}",
        not_done.message
    );
}

#[tokio::test]
async fn get_goal_file_reports_disk_errors() {
    let fx = spawn_with_goal_files(
        "goal-preview-disk",
        vec![
            ("del.md", b"delete me".to_vec()),
            ("grow.md", b"small".to_vec()),
            ("bin.md", b"text".to_vec()),
            ("sym.md", b"original".to_vec()),
            ("noperm.md", b"locked".to_vec()),
        ],
    )
    .await;
    let parent_dir = fx.work.join("parent");
    let del = parent_dir.join("del.md");
    let grow = parent_dir.join("grow.md");
    let bin = parent_dir.join("bin.md");
    let sym = parent_dir.join("sym.md");
    let noperm = parent_dir.join("noperm.md");
    let del_path = canonical_string(&del);
    let grow_path = canonical_string(&grow);
    let bin_path = canonical_string(&bin);
    let sym_path = canonical_string(&sym);
    let noperm_path = canonical_string(&noperm);
    let conn = hello_conn(&fx.hub);

    std::fs::remove_file(&del).unwrap();
    let err_del = ref_server::api::handle(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id.clone(),
            call_id: fx.call_id.clone(),
            path: del_path,
        },
    )
    .await
    .unwrap_err();
    assert!(
        err_del.message.contains("Cannot read goal file"),
        "{}",
        err_del.message
    );

    std::fs::write(&grow, vec![b'x'; 64 * 1024 + 1]).unwrap();
    let err_grow = ref_server::api::handle(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id.clone(),
            call_id: fx.call_id.clone(),
            path: grow_path,
        },
    )
    .await
    .unwrap_err();
    assert!(
        err_grow.message.contains("too large"),
        "{}",
        err_grow.message
    );

    std::fs::write(&bin, b"abc\0def").unwrap();
    let err_bin = ref_server::api::handle(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id.clone(),
            call_id: fx.call_id.clone(),
            path: bin_path,
        },
    )
    .await
    .unwrap_err();
    assert!(
        err_bin.message.contains("not valid UTF-8"),
        "{}",
        err_bin.message
    );

    #[cfg(unix)]
    {
        let target = parent_dir.join("target.md");
        std::fs::write(&target, "redirected").unwrap();
        std::fs::remove_file(&sym).unwrap();
        std::os::unix::fs::symlink(&target, &sym).unwrap();
        let err_sym = ref_server::api::handle(
            &fx.hub,
            &conn,
            Request::GetGoalFile {
                session_id: fx.parent.id.clone(),
                message_id: fx.msg_id.clone(),
                call_id: fx.call_id.clone(),
                path: sym_path,
            },
        )
        .await
        .unwrap_err();
        assert!(
            err_sym.message.contains("resolves to another path"),
            "{}",
            err_sym.message
        );

        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&noperm, std::fs::Permissions::from_mode(0o000)).unwrap();
            let err_perm = ref_server::api::handle(
                &fx.hub,
                &conn,
                Request::GetGoalFile {
                    session_id: fx.parent.id.clone(),
                    message_id: fx.msg_id,
                    call_id: fx.call_id,
                    path: noperm_path,
                },
            )
            .await
            .unwrap_err();
            let _ = std::fs::set_permissions(&noperm, std::fs::Permissions::from_mode(0o600));
            assert!(
                err_perm.message.contains("Cannot read goal file"),
                "{}",
                err_perm.message
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (sym_path, noperm_path);
    }
}

#[tokio::test]
async fn observer_can_preview_bound_goal_files_only() {
    let fx = spawn_with_goal_files(
        "goal-preview-observer",
        vec![("spec.md", b"observer ok".to_vec())],
    )
    .await;
    let spec_path = canonical_string(&fx.work.join("parent").join("spec.md"));
    let other = fx.work.join("parent").join("other.md");
    std::fs::write(&other, "nope").unwrap();
    let other_path = canonical_string(&other);

    let observer = hello_conn(&fx.hub);
    observer.lock().readonly = true;
    let res = call(
        &fx.hub,
        &observer,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id.clone(),
            call_id: fx.call_id.clone(),
            path: spec_path.clone(),
        },
    )
    .await;
    let file: GoalFileContent = serde_json::from_value(res["file"].clone()).unwrap();
    assert_eq!(
        file,
        GoalFileContent::Text {
            path: spec_path,
            bytes: 11,
            text: "observer ok".into(),
        }
    );

    let err = ref_server::api::handle(
        &fx.hub,
        &observer,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id,
            call_id: fx.call_id,
            path: other_path,
        },
    )
    .await
    .unwrap_err();
    assert_ne!(err.code, Some(ref_proto::ERR_READ_ONLY));
    assert!(err.message.contains("not a goal file"), "{}", err.message);
}

#[tokio::test]
async fn get_goal_file_requires_live_session() {
    let fx = spawn_with_goal_files(
        "goal-preview-not-live",
        vec![("spec.md", b"hello".to_vec())],
    )
    .await;
    let spec_path = canonical_string(&fx.work.join("parent").join("spec.md"));
    let parent_id = fx.parent.id.clone();
    let conn = hello_conn(&fx.hub);
    call(
        &fx.hub,
        &conn,
        Request::Close {
            session_id: parent_id.clone(),
        },
    )
    .await;
    wait_until("parent closed", TIMEOUT, || {
        fx.hub.session(&parent_id).is_none()
    })
    .await;

    let err = ref_server::api::handle(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: parent_id,
            message_id: fx.msg_id,
            call_id: fx.call_id,
            path: spec_path,
        },
    )
    .await
    .unwrap_err();
    assert!(err.message.contains("not live"), "{}", err.message);
}

#[tokio::test]
async fn get_goal_file_rechecks_read_permission() {
    let fx = spawn_with_goal_files(
        "goal-preview-recheck-perm",
        vec![("spec.md", b"hello".to_vec())],
    )
    .await;
    let spec_path = canonical_string(&fx.work.join("parent").join("spec.md"));
    let conn = hello_conn(&fx.hub);
    call(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id.clone(),
            call_id: fx.call_id.clone(),
            path: spec_path.clone(),
        },
    )
    .await;

    {
        let mut st = fx.parent.lock();
        let mut cfg = (*st.cfg).clone();
        cfg.permission = perms(json!({ "read": { "*": "deny" } }));
        st.cfg = Arc::new(cfg);
    }

    let err = ref_server::api::handle(
        &fx.hub,
        &conn,
        Request::GetGoalFile {
            session_id: fx.parent.id.clone(),
            message_id: fx.msg_id,
            call_id: fx.call_id,
            path: spec_path,
        },
    )
    .await
    .unwrap_err();
    assert!(err.message.contains("`read` permission"), "{}", err.message);
}
