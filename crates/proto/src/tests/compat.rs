//! Frames that older clients send must keep parsing.

use crate::*;
use serde_json::json;

#[test]
fn markdown_image_ids_are_disjoint() {
    let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let id = format!("a:b:m2:{digest}");
    assert_eq!(parse_markdown_image_id(&id), Some(("a:b", 2, digest)));
    assert_eq!(image_message_id(&id), Some("a:b"));
    assert!(parse_image_id(&id).is_none());
    assert!(parse_goal_image_id(&id).is_none());
    assert!(parse_markdown_image_id(&image_id("a:b", 0, 1)).is_none());
    assert!(parse_markdown_image_id(&goal_image_id("a:b", 1)).is_none());
    assert!(parse_markdown_image_id(&format!("a:m0:{digest}")).is_some());
    for prefix in [
        ":m0",
        "a:m",
        "a:m00",
        "a:m02",
        "a:m+2",
        "a:m-1",
        "a:M2",
        "a:m18446744073709551616",
    ] {
        assert!(parse_markdown_image_id(&format!("{prefix}:{digest}")).is_none());
    }
    for bad in [
        digest.to_uppercase(),
        digest[..63].to_string(),
        format!("{digest}0"),
        "g".repeat(64),
    ] {
        assert!(parse_markdown_image_id(&format!("a:m2:{bad}")).is_none());
    }
}

/// Protocol 1 clients know no notifications: their `hello` has no `notify` field.
#[test]
fn hello_without_notify_still_parses() {
    let old = json!({
        "id": 1,
        "op": "hello",
        "client": "ref",
        "version": 1,
        "cwd": "/home/user/project",
        "token": "secret",
    });
    let frame: ClientFrame = serde_json::from_value(old).expect("old hello parses");
    match frame.req {
        Request::Hello {
            version, notify, ..
        } => {
            assert_eq!(version, 1);
            assert!(notify.is_empty(), "no notification kinds without the field");
        }
        other => panic!("not a hello: {other:?}"),
    }
}

/// A snapshot from a protocol 2 server has no `pending_questions`.
#[test]
fn snapshot_without_questions_still_parses() {
    let mut value = serde_json::to_value(super::samples::snapshot()).unwrap();
    value.as_object_mut().unwrap().remove("pending_questions");
    let snapshot: SessionSnapshot = serde_json::from_value(value).expect("old snapshot parses");
    assert!(snapshot.pending_questions.is_empty());
}

/// `custom` defaults to true and options are not preselected unless they say so.
#[test]
fn question_defaults() {
    let q: Question = serde_json::from_value(json!({
        "question": "Which?",
        "header": "Pick",
        "options": [{"label": "A", "description": "first"}],
    }))
    .unwrap();
    assert!(q.custom && !q.multiple && !q.options[0].default);
}

/// A response from a 0.2.0 server has no `code` field; a coded response round-trips.
#[test]
fn response_code_is_optional_and_round_trips() {
    let legacy: ServerFrame = serde_json::from_value(json!({
        "kind": "response",
        "id": 1,
        "ok": false,
        "result": null,
        "error": NO_PENDING_QUESTION,
    }))
    .unwrap();
    match legacy {
        ServerFrame::Response {
            ok, error, code, ..
        } => {
            assert!(!ok);
            assert_eq!(error.as_deref(), Some(NO_PENDING_QUESTION));
            assert_eq!(code, None);
        }
        other => panic!("not a response: {other:?}"),
    }

    let coded = ServerFrame::Response {
        id: 2,
        ok: false,
        result: serde_json::Value::Null,
        error: Some(NO_PENDING_QUESTION.into()),
        code: Some(ERR_NO_PENDING_QUESTION.into()),
    };
    let json = serde_json::to_string(&coded).unwrap();
    assert!(json.contains("\"code\":\"no_pending_question\""), "{json}");
    let back: ServerFrame = serde_json::from_str(&json).unwrap();
    match back {
        ServerFrame::Response { code, .. } => {
            assert_eq!(code.as_deref(), Some(ERR_NO_PENDING_QUESTION));
        }
        other => panic!("not a response: {other:?}"),
    }
}

/// A `PermissionRequest` from a 0.2.0 server has no `preview`; with `preview` it round-trips.
#[test]
fn permission_request_preview_is_optional_and_round_trips() {
    let legacy: PermissionRequest = serde_json::from_value(json!({
        "session_id": "s1",
        "message_id": "m1",
        "call_id": "c1",
        "tool": "edit",
        "purpose": "Fix bug",
        "input": {"path": "a.rs"},
        "time": 123,
    }))
    .unwrap();
    assert_eq!(legacy.preview, None);
    let legacy_json = serde_json::to_string(&legacy).unwrap();
    assert!(!legacy_json.contains("preview"), "{legacy_json}");

    let with_preview = PermissionRequest {
        preview: Some(EditPreview {
            diff: "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n".into(),
            added: 1,
            removed: 1,
            truncated: true,
        }),
        ..legacy
    };
    let json = serde_json::to_string(&with_preview).unwrap();
    let back: PermissionRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(back.preview, with_preview.preview);
}

/// Bare `get_config` and `list_dirs` without v5 optional fields still parse.
#[test]
fn bare_get_config_and_list_dirs_still_parse() {
    let gc: ClientFrame = serde_json::from_value(json!({"id": 2, "op": "get_config"})).unwrap();
    match &gc.req {
        Request::GetConfig { cwd } => assert_eq!(cwd, &None),
        other => panic!("not get_config: {other:?}"),
    }
    let gc_json = serde_json::to_value(&gc).unwrap();
    assert_eq!(gc_json, json!({"id": 2, "op": "get_config"}));

    let ld: ClientFrame =
        serde_json::from_value(json!({"id": 3, "op": "list_dirs", "path": "."})).unwrap();
    match ld.req {
        Request::ListDirs {
            path,
            cwd,
            include_files,
        } => {
            assert_eq!(path, ".");
            assert_eq!(cwd, None);
            assert!(!include_files);
        }
        other => panic!("not list_dirs: {other:?}"),
    }
}

/// `complete_shell` parses with and without optional `cursor`/`limit`, and `ShellCompletionItem` round-trips.
#[test]
fn complete_shell_optional_fields_and_roundtrip() {
    let minimal: ClientFrame = serde_json::from_value(json!({
        "id": 44,
        "op": "complete_shell",
        "cwd": "/home/user/project",
        "line": "git che",
    }))
    .expect("minimal complete_shell parses");
    match &minimal.req {
        Request::CompleteShell {
            cwd,
            line,
            cursor,
            limit,
        } => {
            assert_eq!(cwd, "/home/user/project");
            assert_eq!(line, "git che");
            assert_eq!(*cursor, None);
            assert_eq!(*limit, None);
        }
        other => panic!("not complete_shell: {other:?}"),
    }
    let min_val = serde_json::to_value(&minimal).unwrap();
    assert_eq!(
        min_val,
        json!({
            "id": 44,
            "op": "complete_shell",
            "cwd": "/home/user/project",
            "line": "git che",
        })
    );

    let full = ClientFrame {
        id: Some(45),
        req: Request::CompleteShell {
            cwd: "/home/user/project".into(),
            line: "git che".into(),
            cursor: Some(7),
            limit: Some(50),
        },
    };
    let json = serde_json::to_string(&full).unwrap();
    let back: ClientFrame = serde_json::from_str(&json).unwrap();
    match back.req {
        Request::CompleteShell { cursor, limit, .. } => {
            assert_eq!(cursor, Some(7));
            assert_eq!(limit, Some(50));
        }
        other => panic!("not complete_shell: {other:?}"),
    }

    let bare_item: ShellCompletionItem =
        serde_json::from_value(json!({"value": "status"})).unwrap();
    assert_eq!(bare_item.description, "");
    let bare_json = serde_json::to_value(&bare_item).unwrap();
    assert_eq!(bare_json, json!({"value": "status"}));
}

#[test]
fn messages_before_and_range_roundtrip() {
    let before_req: ClientFrame = serde_json::from_value(json!({
        "id": 7,
        "op": "messages",
        "session_id": "ses_1",
        "before": "msg_1",
        "limit": 50
    }))
    .unwrap();
    match &before_req.req {
        Request::Messages {
            session_id,
            before,
            start_seq,
            end_seq,
            limit,
        } => {
            assert_eq!(session_id, "ses_1");
            assert_eq!(before.as_deref(), Some("msg_1"));
            assert_eq!(*start_seq, None);
            assert_eq!(*end_seq, None);
            assert_eq!(*limit, Some(50));
        }
        other => panic!("not messages: {other:?}"),
    }

    let range_req: ClientFrame = serde_json::from_value(json!({
        "id": 8,
        "op": "messages",
        "session_id": "ses_1",
        "start_seq": 10,
        "end_seq": 60
    }))
    .unwrap();
    match &range_req.req {
        Request::Messages {
            before,
            start_seq,
            end_seq,
            limit,
            ..
        } => {
            assert_eq!(*before, None);
            assert_eq!(*start_seq, Some(10));
            assert_eq!(*end_seq, Some(60));
            assert_eq!(*limit, None);
        }
        other => panic!("not messages: {other:?}"),
    }
}

#[test]
fn snapshot_and_reset_without_layout_metas_still_parse() {
    let mut value = serde_json::to_value(super::samples::snapshot()).unwrap();
    let obj = value.as_object_mut().unwrap();
    obj.remove("total_messages");
    obj.remove("start_seq");
    obj.remove("layout_metas");
    let snapshot: SessionSnapshot = serde_json::from_value(value).unwrap();
    assert_eq!(snapshot.total_messages, 0);
    assert_eq!(snapshot.start_seq, 0);
    assert!(snapshot.layout_metas.is_empty());

    let reset: SessionEvent = serde_json::from_value(json!({
        "type": "reset",
        "messages": [],
        "more_before": false
    }))
    .unwrap();
    match reset {
        SessionEvent::Reset {
            total_messages,
            start_seq,
            layout_metas,
            ..
        } => {
            assert_eq!(total_messages, 0);
            assert_eq!(start_seq, 0);
            assert!(layout_metas.is_empty());
        }
        other => panic!("not reset: {other:?}"),
    }
}

#[test]
fn retry_now_and_stash_defaults_roundtrip() {
    let retry: ClientFrame = serde_json::from_value(json!({
        "id": 46,
        "op": "retry_now",
        "session_id": "ses_1"
    }))
    .unwrap();
    assert!(matches!(retry.req, Request::RetryNow { .. }));

    let add: ClientFrame = serde_json::from_value(json!({
        "id": 53,
        "op": "add_to_group",
        "group_id": "grp_1",
        "session_id": "ses_1"
    }))
    .unwrap();
    match add.req {
        Request::AddToGroup {
            position,
            stash_live,
            ..
        } => {
            assert_eq!(position, None);
            assert!(stash_live);
        }
        other => panic!("not add_to_group: {other:?}"),
    }
}

#[test]
fn compaction_stream_defaults_and_roundtrip() {
    let minimal: SessionEvent = serde_json::from_value(json!({
        "type": "compaction_stream",
        "text_delta": "hello"
    }))
    .unwrap();
    match minimal {
        SessionEvent::CompactionStream {
            reset,
            text_delta,
            reasoning_delta,
            model,
            note,
            done,
        } => {
            assert!(!reset);
            assert_eq!(text_delta, "hello");
            assert_eq!(reasoning_delta, "");
            assert_eq!(model, None);
            assert_eq!(note, None);
            assert!(!done);
        }
        other => panic!("not compaction_stream: {other:?}"),
    }
}

#[test]
fn snapshot_and_reset_last_compaction_seq_optional_and_roundtrips() {
    let mut snap = super::samples::snapshot();
    assert_eq!(snap.last_compaction_seq, None);
    let omitted = serde_json::to_value(&snap).unwrap();
    assert!(omitted.get("last_compaction_seq").is_none());
    let parsed_omitted: SessionSnapshot = serde_json::from_value(omitted).unwrap();
    assert_eq!(parsed_omitted.last_compaction_seq, None);

    snap.last_compaction_seq = Some(42);
    let with_seq = serde_json::to_string(&snap).unwrap();
    assert!(
        with_seq.contains("\"last_compaction_seq\":42"),
        "{with_seq}"
    );
    let parsed_with_seq: SessionSnapshot = serde_json::from_str(&with_seq).unwrap();
    assert_eq!(parsed_with_seq.last_compaction_seq, Some(42));

    let reset_none = SessionEvent::Reset {
        messages: vec![],
        more_before: false,
        total_messages: 0,
        start_seq: 0,
        layout_metas: vec![],
        last_compaction_seq: None,
    };
    let reset_omitted = serde_json::to_value(&reset_none).unwrap();
    assert!(reset_omitted.get("last_compaction_seq").is_none());
    let parsed_reset_none: SessionEvent = serde_json::from_value(reset_omitted).unwrap();
    match parsed_reset_none {
        SessionEvent::Reset {
            last_compaction_seq,
            ..
        } => assert_eq!(last_compaction_seq, None),
        other => panic!("not reset: {other:?}"),
    }

    let reset_some = SessionEvent::Reset {
        messages: vec![],
        more_before: false,
        total_messages: 50,
        start_seq: 45,
        layout_metas: vec![],
        last_compaction_seq: Some(42),
    };
    let reset_json = serde_json::to_string(&reset_some).unwrap();
    assert!(
        reset_json.contains("\"last_compaction_seq\":42"),
        "{reset_json}"
    );
    let parsed_reset_some: SessionEvent = serde_json::from_str(&reset_json).unwrap();
    match parsed_reset_some {
        SessionEvent::Reset {
            last_compaction_seq,
            ..
        } => assert_eq!(last_compaction_seq, Some(42)),
        other => panic!("not reset: {other:?}"),
    }
}

#[test]
fn run_tool_now_optional_call_id_and_roundtrip() {
    let without_call_id: ClientFrame = serde_json::from_value(json!({
        "id": 61,
        "op": "run_tool_now",
        "session_id": "ses_1"
    }))
    .unwrap();
    match &without_call_id.req {
        Request::RunToolNow {
            session_id,
            call_id,
        } => {
            assert_eq!(session_id, "ses_1");
            assert_eq!(*call_id, None);
        }
        other => panic!("not run_tool_now: {other:?}"),
    }
    let omitted_val = serde_json::to_value(&without_call_id).unwrap();
    assert_eq!(
        omitted_val,
        json!({
            "id": 61,
            "op": "run_tool_now",
            "session_id": "ses_1"
        })
    );

    let with_call_id = ClientFrame {
        id: Some(62),
        req: Request::RunToolNow {
            session_id: "ses_1".into(),
            call_id: Some("call_1".into()),
        },
    };
    let encoded = serde_json::to_string(&with_call_id).unwrap();
    assert!(encoded.contains("\"call_id\":\"call_1\""), "{encoded}");
    let back: ClientFrame = serde_json::from_str(&encoded).unwrap();
    match back.req {
        Request::RunToolNow {
            session_id,
            call_id,
        } => {
            assert_eq!(session_id, "ses_1");
            assert_eq!(call_id.as_deref(), Some("call_1"));
        }
        other => panic!("not run_tool_now: {other:?}"),
    }
}

#[test]
fn resolve_sessions_roundtrips() {
    let parsed: ClientFrame = serde_json::from_value(json!({
        "id": 62,
        "op": "resolve_sessions",
        "queries": ["ses_1", "worker"]
    }))
    .unwrap();
    match &parsed.req {
        Request::ResolveSessions { queries } => {
            assert_eq!(queries, &["ses_1", "worker"]);
        }
        other => panic!("not resolve_sessions: {other:?}"),
    }
    let encoded = serde_json::to_string(&parsed).unwrap();
    let back: ClientFrame = serde_json::from_str(&encoded).unwrap();
    match back.req {
        Request::ResolveSessions { queries } => {
            assert_eq!(queries, vec!["ses_1", "worker"]);
        }
        other => panic!("not resolve_sessions: {other:?}"),
    }

    let empty = ClientFrame {
        id: Some(63),
        req: Request::ResolveSessions { queries: vec![] },
    };
    let empty_val = serde_json::to_value(&empty).unwrap();
    assert_eq!(
        empty_val,
        json!({"id": 63, "op": "resolve_sessions", "queries": []})
    );
    let empty_back: ClientFrame = serde_json::from_value(empty_val).unwrap();
    match empty_back.req {
        Request::ResolveSessions { queries } => assert!(queries.is_empty()),
        other => panic!("not resolve_sessions: {other:?}"),
    }
}

/// Legacy `{ "kind": "history_changed" }` without `change`/`total` and `SessionInfo` without `closed_at` still parse.
#[test]
fn history_changed_and_closed_at_compat() {
    let legacy_frame: ServerFrame =
        serde_json::from_value(json!({ "kind": "history_changed" })).unwrap();
    match legacy_frame {
        ServerFrame::HistoryChanged { change, total } => {
            assert_eq!(change, None);
            assert_eq!(total, None);
        }
        other => panic!("not history_changed: {other:?}"),
    }

    let mut info_val = serde_json::to_value(super::samples::closed_info()).unwrap();
    let removed = info_val.as_object_mut().unwrap().remove("closed_at");
    assert!(removed.is_some());
    let legacy_info: SessionInfo = serde_json::from_value(info_val).unwrap();
    assert_eq!(legacy_info.closed_at, None);

    let rich = ServerFrame::HistoryChanged {
        change: Some(HistoryChange::Upserted {
            session: super::samples::closed_info(),
        }),
        total: Some(42),
    };
    let json = serde_json::to_string(&rich).unwrap();
    assert!(json.contains("\"closed_at\":"), "{json}");
    let back: ServerFrame = serde_json::from_str(&json).unwrap();
    match back {
        ServerFrame::HistoryChanged { change, total } => {
            assert_eq!(total, Some(42));
            match change {
                Some(HistoryChange::Upserted { session }) => {
                    assert!(session.closed_at.is_some());
                }
                other => panic!("unexpected change: {other:?}"),
            }
        }
        other => panic!("not history_changed: {other:?}"),
    }
}

#[test]
fn hello_relaunch_fields_optional_and_roundtrip() {
    let minimal: ClientFrame = serde_json::from_value(json!({
        "id": 1,
        "op": "hello",
        "client": "ref-tui",
        "version": PROTOCOL_VERSION,
        "cwd": "/home/user/project",
        "token": "secret",
        "notify": [],
    }))
    .expect("minimal hello parses");
    match &minimal.req {
        Request::Hello {
            client_pid,
            relaunch_args,
            client_cwd,
            ..
        } => {
            assert_eq!(*client_pid, None);
            assert_eq!(*relaunch_args, None);
            assert_eq!(*client_cwd, None);
        }
        other => panic!("not hello: {other:?}"),
    }
    let minimal_val = serde_json::to_value(&minimal).unwrap();
    assert!(minimal_val.get("client_pid").is_none());
    assert!(minimal_val.get("relaunch_args").is_none());
    assert!(minimal_val.get("client_cwd").is_none());

    let full = ClientFrame {
        id: Some(2),
        req: Request::Hello {
            client: "ref-tui".into(),
            version: PROTOCOL_VERSION,
            cwd: "/home/user/project".into(),
            token: Some("secret".into()),
            notify: vec![NotifyKind::TurnDone],
            client_pid: Some(4242),
            relaunch_args: Some(vec!["--attach".into(), "ses_1".into()]),
            client_cwd: Some("/home/user/work".into()),
        },
    };
    let encoded = serde_json::to_string(&full).unwrap();
    assert!(encoded.contains("\"client_pid\":4242"), "{encoded}");
    assert!(encoded.contains("\"relaunch_args\":"), "{encoded}");
    assert!(encoded.contains("\"client_cwd\":"), "{encoded}");
    let back: ClientFrame = serde_json::from_str(&encoded).unwrap();
    match back.req {
        Request::Hello {
            client_pid,
            relaunch_args,
            client_cwd,
            ..
        } => {
            assert_eq!(client_pid, Some(4242));
            assert_eq!(
                relaunch_args,
                Some(vec!["--attach".to_string(), "ses_1".to_string()])
            );
            assert_eq!(client_cwd.as_deref(), Some("/home/user/work"));
        }
        other => panic!("not hello: {other:?}"),
    }
}

#[test]
fn update_requests_and_frames_roundtrip() {
    let check: ClientFrame = serde_json::from_value(json!({
        "id": 64,
        "op": "check_update",
    }))
    .unwrap();
    match &check.req {
        Request::CheckUpdate {
            force,
            include_prerelease,
        } => {
            assert_eq!(*force, None);
            assert_eq!(*include_prerelease, None);
        }
        other => panic!("not check_update: {other:?}"),
    }
    assert_eq!(
        serde_json::to_value(&check).unwrap(),
        json!({"id": 64, "op": "check_update"})
    );

    let list: ClientFrame = serde_json::from_value(json!({
        "id": 65,
        "op": "list_releases",
    }))
    .unwrap();
    match &list.req {
        Request::ListReleases {
            page,
            per_page,
            include_prerelease,
            summary_only,
        } => {
            assert_eq!(*page, None);
            assert_eq!(*per_page, None);
            assert_eq!(*include_prerelease, None);
            assert_eq!(*summary_only, None);
        }
        other => panic!("not list_releases: {other:?}"),
    }
    assert_eq!(
        serde_json::to_value(&list).unwrap(),
        json!({"id": 65, "op": "list_releases"})
    );

    let catalog_req = ClientFrame {
        id: Some(69),
        req: Request::ListReleases {
            page: None,
            per_page: None,
            include_prerelease: Some(true),
            summary_only: Some(true),
        },
    };
    let catalog_json = serde_json::to_value(&catalog_req).unwrap();
    assert_eq!(
        catalog_json,
        json!({
            "id": 69,
            "op": "list_releases",
            "include_prerelease": true,
            "summary_only": true,
        })
    );
    let catalog_back: ClientFrame = serde_json::from_value(catalog_json).unwrap();
    match catalog_back.req {
        Request::ListReleases { summary_only, .. } => assert_eq!(summary_only, Some(true)),
        other => panic!("not list_releases: {other:?}"),
    }

    let notes: ClientFrame = serde_json::from_value(json!({
        "id": 68,
        "op": "get_release_notes",
        "tag": "v0.2.7",
    }))
    .unwrap();
    match &notes.req {
        Request::GetReleaseNotes { tag } => assert_eq!(tag, "v0.2.7"),
        other => panic!("not get_release_notes: {other:?}"),
    }
    let notes_encoded = serde_json::to_string(&notes).unwrap();
    let notes_back: ClientFrame = serde_json::from_str(&notes_encoded).unwrap();
    assert_eq!(
        serde_json::to_value(&notes_back).unwrap(),
        json!({"id": 68, "op": "get_release_notes", "tag": "v0.2.7"})
    );
    let apply: ClientFrame = serde_json::from_value(json!({
        "id": 66,
        "op": "apply_update",
    }))
    .unwrap();
    match &apply.req {
        Request::ApplyUpdate {
            tag,
            include_prerelease,
        } => {
            assert_eq!(*tag, None);
            assert_eq!(*include_prerelease, None);
        }
        other => panic!("not apply_update: {other:?}"),
    }
    assert_eq!(
        serde_json::to_value(&apply).unwrap(),
        json!({"id": 66, "op": "apply_update"})
    );

    assert_eq!(
        is_release_build(),
        RELEASE_TARGET.is_some() && !APP_VERSION.contains("-dev")
    );
}

#[test]
fn goal_fields_optional_and_roundtrip() {
    let mut info_val = serde_json::to_value(super::samples::info()).unwrap();
    assert!(info_val.get("goal").is_none());
    let legacy_info: SessionInfo = serde_json::from_value(info_val.clone()).unwrap();
    assert_eq!(legacy_info.goal, None);

    let goal = SessionGoal {
        text: "Keep tests green".into(),
        files: vec!["README.md".into()],
    };
    assert!(!goal.is_empty());
    assert!(SessionGoal::default().is_empty());
    assert!(GoalUpdate::default().is_empty());
    info_val["goal"] = serde_json::to_value(&goal).unwrap();
    let parsed_info: SessionInfo = serde_json::from_value(info_val).unwrap();
    assert_eq!(parsed_info.goal, Some(goal.clone()));

    let mut msg = super::samples::user_message();
    let msg_val = serde_json::to_value(&msg).unwrap();
    assert!(msg_val.get("goal_context").is_none());
    let legacy_msg: Message = serde_json::from_value(msg_val).unwrap();
    assert_eq!(legacy_msg.goal_context, None);

    let raw_png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";
    msg.goal_context = Some(GoalInjection {
        text: "<session_goal>\n<text>\nKeep tests green\n</text>\n</session_goal>".into(),
        images: vec![ImageData::new("image/png", raw_png)],
    });
    let stub_id = goal_image_id(&msg.id, 0);
    assert_eq!(stub_id, format!("{}:g:0", msg.id));
    assert_eq!(image_message_id(&stub_id), Some(msg.id.as_str()));
    assert_eq!(parse_goal_image_id(&stub_id), Some((msg.id.as_str(), 0)));
    assert_eq!(parse_image_id(&stub_id), None);
    assert_eq!(msg.image(&stub_id).unwrap().data, raw_png);
    assert_eq!(msg.image(&goal_image_id("other", 0)), None);

    let mut stripped = msg.clone();
    stripped.strip_image_data();
    let stub = stripped.image(&stub_id).unwrap();
    assert!(stub.is_stub());
    assert_eq!(stub.id.as_deref(), Some(stub_id.as_str()));
    assert!(stub.size.is_some());

    let create_legacy: ClientFrame = serde_json::from_value(json!({
        "id": 5,
        "op": "create_session",
        "cwd": "/home/user/project",
    }))
    .unwrap();
    assert!(matches!(
        create_legacy.req,
        Request::CreateSession { goal: None, .. }
    ));
    let create_json = serde_json::to_value(&create_legacy).unwrap();
    assert!(create_json.get("goal").is_none());
    assert_eq!(
        create_json,
        json!({
            "id": 5,
            "op": "create_session",
            "cwd": "/home/user/project",
            "agent": null,
            "model": null,
            "name": null,
        })
    );

    let attach_legacy: ClientFrame = serde_json::from_value(json!({
        "id": 6,
        "op": "attach",
        "session_id": "ses_1",
        "foreground": true,
    }))
    .unwrap();
    assert!(matches!(
        attach_legacy.req,
        Request::Attach { goal: None, .. }
    ));
    let attach_json = serde_json::to_value(&attach_legacy).unwrap();
    assert!(attach_json.get("goal").is_none());
    assert_eq!(
        attach_json,
        json!({"id": 6, "op": "attach", "session_id": "ses_1", "foreground": true, "limit": null})
    );

    let attach_upd = ClientFrame {
        id: Some(7),
        req: Request::Attach {
            session_id: "ses_1".into(),
            foreground: true,
            limit: None,
            goal: Some(GoalUpdate {
                text: None,
                files: Some(vec!["a.md".into()]),
            }),
        },
    };
    let upd_json = serde_json::to_value(&attach_upd).unwrap();
    assert_eq!(
        upd_json,
        json!({"id": 7, "op": "attach", "session_id": "ses_1", "foreground": true, "limit": null, "goal": {"files": ["a.md"]}})
    );
    let upd_back: ClientFrame = serde_json::from_value(upd_json).unwrap();
    match upd_back.req {
        Request::Attach { goal, .. } => {
            assert_eq!(
                goal,
                Some(GoalUpdate {
                    text: None,
                    files: Some(vec!["a.md".into()]),
                })
            );
        }
        other => panic!("not attach: {other:?}"),
    }

    let set_goal = ClientFrame {
        id: Some(8),
        req: Request::SetGoal {
            session_id: "ses_1".into(),
            goal: Some(goal.clone()),
        },
    };
    let encoded = serde_json::to_string(&set_goal).unwrap();
    let back: ClientFrame = serde_json::from_str(&encoded).unwrap();
    match back.req {
        Request::SetGoal {
            session_id,
            goal: parsed_goal,
        } => {
            assert_eq!(session_id, "ses_1");
            assert_eq!(parsed_goal, Some(goal));
        }
        other => panic!("not set_goal: {other:?}"),
    }
}

#[test]
fn config_subscription_fields_optional_and_roundtrip() {
    assert_eq!(DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES, 60);
    assert_eq!(MIN_SUBSCRIPTION_INTERVAL_MINUTES, 5);

    let legacy_entry: ConfigFileEntry = serde_json::from_value(json!({
        "file": "ref.json",
        "active": true,
        "exists": true,
        "summary": "1 provider",
        "modified_at": 1_760_000_000_000i64,
        "size": 42,
    }))
    .expect("legacy ConfigFileEntry parses");
    assert!(!legacy_entry.is_external);
    assert_eq!(legacy_entry.subscription, None);
    let legacy_entry_val = serde_json::to_value(&legacy_entry).unwrap();
    assert_eq!(legacy_entry_val["is_external"], json!(false));
    assert!(legacy_entry_val.get("subscription").is_none());

    let full_entry = ConfigFileEntry {
        is_external: true,
        subscription: Some(ConfigSubscription {
            name: Some("Team".into()),
            url: "https://example.com/ref.json".into(),
            auto_update: true,
            interval_minutes: 30,
            update_on_startup: false,
            last_checked_at: Some(1_760_000_001_000),
            last_updated_at: Some(1_760_000_001_000),
            last_error: Some("timeout".into()),
        }),
        ..legacy_entry
    };
    let full_entry_json = serde_json::to_string(&full_entry).unwrap();
    let full_entry_back: ConfigFileEntry = serde_json::from_str(&full_entry_json).unwrap();
    assert_eq!(full_entry_back, full_entry);

    let create_legacy: ClientFrame = serde_json::from_value(json!({
        "id": 40,
        "op": "create_config_file",
        "label": "Experiment",
        "clone_current": true,
    }))
    .expect("legacy create_config_file parses");
    match &create_legacy.req {
        Request::CreateConfigFile {
            label,
            clone_current,
            content,
            cwd,
            file,
            subscription,
        } => {
            assert_eq!(label.as_deref(), Some("Experiment"));
            assert!(*clone_current);
            assert_eq!(*content, None);
            assert_eq!(*cwd, None);
            assert_eq!(*file, None);
            assert_eq!(*subscription, None);
        }
        other => panic!("not create_config_file: {other:?}"),
    }
    let create_legacy_val = serde_json::to_value(&create_legacy).unwrap();
    assert!(create_legacy_val.get("file").is_none());
    assert!(create_legacy_val.get("subscription").is_none());

    let minimal_input: ConfigSubscriptionInput = serde_json::from_value(json!({
        "url": "https://example.com/ref.json",
    }))
    .expect("minimal ConfigSubscriptionInput parses");
    assert_eq!(minimal_input.name, None);
    assert!(!minimal_input.auto_update);
    assert_eq!(
        minimal_input.interval_minutes,
        DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES
    );
    assert_eq!(minimal_input.update_on_startup, None);

    let set_sub = ClientFrame {
        id: Some(70),
        req: Request::SetConfigSubscription {
            file: "/tmp/external.json".into(),
            subscription: Some(ConfigSubscriptionInput {
                name: Some("Team config".into()),
                url: "https://example.com/ref.json".into(),
                auto_update: true,
                interval_minutes: 15,
                update_on_startup: Some(true),
            }),
            cwd: Some("/home/user/project".into()),
            expected_revision: Some("rev-1".into()),
        },
    };
    let set_sub_json = serde_json::to_string(&set_sub).unwrap();
    let set_sub_back: ClientFrame = serde_json::from_str(&set_sub_json).unwrap();
    match set_sub_back.req {
        Request::SetConfigSubscription {
            file,
            subscription,
            cwd,
            expected_revision,
        } => {
            assert_eq!(file, "/tmp/external.json");
            assert_eq!(cwd.as_deref(), Some("/home/user/project"));
            assert_eq!(subscription.unwrap().interval_minutes, 15);
            assert_eq!(expected_revision.as_deref(), Some("rev-1"));
        }
        other => panic!("not set_config_subscription: {other:?}"),
    }

    let clear_sub: ClientFrame = serde_json::from_value(json!({
        "id": 71,
        "op": "set_config_subscription",
        "file": "ref.json",
    }))
    .expect("clear set_config_subscription parses");
    match &clear_sub.req {
        Request::SetConfigSubscription {
            file,
            subscription,
            cwd,
            expected_revision,
        } => {
            assert_eq!(file, "ref.json");
            assert_eq!(*subscription, None);
            assert_eq!(*cwd, None);
            assert_eq!(*expected_revision, None);
        }
        other => panic!("not set_config_subscription: {other:?}"),
    }
    let clear_sub_val = serde_json::to_value(&clear_sub).unwrap();
    assert!(clear_sub_val.get("subscription").is_none());
    assert!(clear_sub_val.get("cwd").is_none());
    assert!(clear_sub_val.get("expected_revision").is_none());

    let refresh = ClientFrame {
        id: Some(72),
        req: Request::RefreshConfigSubscription {
            file: "ref.json".into(),
            cwd: Some("/home/user/project".into()),
        },
    };
    let refresh_json = serde_json::to_string(&refresh).unwrap();
    let refresh_back: ClientFrame = serde_json::from_str(&refresh_json).unwrap();
    match refresh_back.req {
        Request::RefreshConfigSubscription { file, cwd } => {
            assert_eq!(file, "ref.json");
            assert_eq!(cwd.as_deref(), Some("/home/user/project"));
        }
        other => panic!("not refresh_config_subscription: {other:?}"),
    }

    let refresh_minimal: ClientFrame = serde_json::from_value(json!({
        "id": 73,
        "op": "refresh_config_subscription",
        "file": "ref.json",
    }))
    .expect("minimal refresh_config_subscription parses");
    let refresh_minimal_val = serde_json::to_value(&refresh_minimal).unwrap();
    assert_eq!(
        refresh_minimal_val,
        json!({
            "id": 73,
            "op": "refresh_config_subscription",
            "file": "ref.json",
        })
    );

    for wire in [
        json!({"op": "save_config_file", "file": "ref.json", "content": "{}"}),
        json!({"op": "delete_config_file", "file": "ref.json"}),
        json!({"op": "delete_config_file", "file": "team.json", "expected_revision": "rev-1"}),
    ] {
        let request: Request = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), wire);
    }

    let info = super::samples::config_files_info();
    let mut legacy = serde_json::to_value(&info).unwrap();
    let parsed: ConfigFilesInfo = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(parsed, info);
    legacy.as_object_mut().unwrap().remove("subscription_edits");
    let parsed: ConfigFilesInfo = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(parsed.subscription_edits, None);
    assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);
}

#[test]
fn reset_target_is_explicit() {
    let all = json!({"kind": "all"});
    let items = json!({
        "kind": "items",
        "ids": ["saved"],
        "draft_paths": [["a.b", "0", "", "a/b"]],
    });
    for target in [all, items] {
        let wire = json!({
            "id": 74,
            "op": "preview_config_reset",
            "file": "ref.json",
            "expected_revision": "rev-1",
            "content": "{}",
            "release_ids": [],
            "target": target,
        });
        let frame: ClientFrame = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(frame).unwrap(), wire);
        for key in [
            "file",
            "expected_revision",
            "content",
            "release_ids",
            "target",
        ] {
            let mut missing = wire.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(serde_json::from_value::<ClientFrame>(missing).is_err());
        }
    }

    for ambiguous in [
        json!({}),
        json!({"ids": ["saved"], "draft_paths": []}),
        json!({"kind": "all", "ids": []}),
        json!({"kind": "all", "draft_paths": []}),
        json!({"kind": "items", "ids": ["saved"]}),
        json!({"kind": "items", "draft_paths": [["a"]]}),
        json!({"kind": "items", "ids": [], "draft_paths": ["a.b"]}),
        json!({"kind": "items", "ids": ["saved"], "draft_paths": [], "all": true}),
    ] {
        assert!(serde_json::from_value::<ResetTarget>(ambiguous).is_err());
    }
}

#[test]
fn reset_preview_keeps_draft_changes_distinct_from_saved_ids() {
    let wire = json!({
        "file": "ref.json",
        "revision": "rev-1",
        "raw_text": "{\"extra\":false}\n",
        "release_ids": ["saved"],
        "changes": [{"path": ["extra"], "kind": "added", "blocked": false}],
    });
    let preview: ConfigResetPreview = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(preview.changes[0].id, None);
    assert_eq!(serde_json::to_value(preview).unwrap(), wire);
}

#[test]
fn goal_file_content_roundtrips_with_type_tag() {
    let text = GoalFileContent::Text {
        path: "/home/user/project/docs/plan.md".into(),
        bytes: 7,
        text: "# Hello".into(),
    };
    let text_val = serde_json::to_value(&text).unwrap();
    assert_eq!(text_val["type"], "text");
    assert_eq!(text_val["bytes"], 7);
    let text_back: GoalFileContent = serde_json::from_value(text_val).unwrap();
    assert_eq!(text_back, text);

    let image = GoalFileContent::Image {
        path: "/home/user/project/docs/shot.png".into(),
        bytes: 70,
        image: ImageData {
            mime: "image/png".into(),
            data: "AAAA".into(),
            id: None,
            size: Some(70),
        },
    };
    let image_val = serde_json::to_value(&image).unwrap();
    assert_eq!(image_val["type"], "image");
    assert!(image_val["image"].get("id").is_none());
    assert_eq!(image_val["image"]["size"], 70);
    let image_back: GoalFileContent = serde_json::from_value(image_val).unwrap();
    assert_eq!(image_back, image);
}
