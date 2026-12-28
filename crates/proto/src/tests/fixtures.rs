//! JSON fixtures in `crates/proto/fixtures`, one directory per protocol type:
//!
//! | directory       | type            | file content                                  |
//! |-----------------|-----------------|-----------------------------------------------|
//! | `request`       | [`ClientFrame`] | a whole client frame (with `id`)              |
//! | `server_frame`  | [`ServerFrame`] | a whole server frame                          |
//! | `session_event` | [`SessionEvent`]| the event inside an `event` frame             |
//! | `part`          | [`Part`]        |                                               |
//! | `tool_state`    | [`ToolState`]   | a bare string                                 |
//! | `delta`         | [`Delta`]       |                                               |
//!
//! `<variant>.json` is the main sample of a variant; more samples of the same variant are
//! `<variant>_<scenario>.json`. The `response_*` files of `server_frame` show the `result` of
//! the answer to each request that has one.

use super::bindings::{declared_literals, declared_variants};
use super::samples::*;
use super::sync::{Tree, read_tree, sync};
use crate::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;

const REQUEST_DIR: &str = "request";
const SERVER_FRAME_DIR: &str = "server_frame";
const SESSION_EVENT_DIR: &str = "session_event";
const PART_DIR: &str = "part";
const TOOL_STATE_DIR: &str = "tool_state";
const DELTA_DIR: &str = "delta";

/// Version shown in the `response_hello` sample, fixed so version bumps do not touch fixtures.
const SAMPLE_SERVER_VERSION: &str = "0.2.0";
/// A 1x1 PNG.
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==";

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

type Samples<T> = Vec<(&'static str, T)>;

fn frame(id: u64, req: Request) -> ClientFrame {
    ClientFrame { id: Some(id), req }
}

fn requests() -> Samples<ClientFrame> {
    let sid = || SESSION_ID.to_string();
    let image = ImageData::new("image/png", PNG_BASE64);
    vec![
        (
            "hello",
            frame(
                1,
                Request::Hello {
                    client: "ref-web".into(),
                    version: PROTOCOL_VERSION,
                    cwd: PROJECT_DIR.into(),
                    token: Some("3f9c1d2e".into()),
                    notify: vec![
                        NotifyKind::Permission,
                        NotifyKind::TurnDone,
                        NotifyKind::TurnError,
                    ],
                    client_pid: None,
                    relaunch_args: None,
                    client_cwd: None,
                },
            ),
        ),
        (
            "get_config",
            frame(
                2,
                Request::GetConfig {
                    cwd: Some(PROJECT_DIR.into()),
                },
            ),
        ),
        ("list_sessions", frame(3, Request::ListSessions)),
        (
            "list_history",
            frame(
                4,
                Request::ListHistory {
                    cwd: Some(PROJECT_DIR.into()),
                    limit: Some(50),
                    offset: None,
                    exclude_live: None,
                    creator: None,
                    query: None,
                },
            ),
        ),
        (
            "create_session",
            frame(
                5,
                Request::CreateSession {
                    cwd: PROJECT_DIR.into(),
                    agent: Some(AGENT.into()),
                    model: Some(model()),
                    name: Some("parser-fix".into()),
                    goal: None,
                },
            ),
        ),
        (
            "attach",
            frame(
                6,
                Request::Attach {
                    session_id: sid(),
                    foreground: true,
                    limit: Some(100),
                    goal: None,
                },
            ),
        ),
        (
            "messages",
            frame(
                7,
                Request::Messages {
                    session_id: sid(),
                    before: Some("msg_user_01".into()),
                    start_seq: None,
                    end_seq: None,
                    limit: Some(100),
                },
            ),
        ),
        (
            "messages_range",
            frame(
                45,
                Request::Messages {
                    session_id: sid(),
                    before: None,
                    start_seq: Some(0),
                    end_seq: Some(50),
                    limit: Some(50),
                },
            ),
        ),
        (
            "get_image",
            frame(
                8,
                Request::GetImage {
                    session_id: sid(),
                    image_id: image_id(MESSAGE_ID, 1, 0),
                },
            ),
        ),
        (
            "get_goal_file",
            frame(
                72,
                Request::GetGoalFile {
                    session_id: sid(),
                    message_id: MESSAGE_ID.into(),
                    call_id: "call_goal".into(),
                    path: "/home/user/project/docs/plan.md".into(),
                },
            ),
        ),
        ("detach", frame(9, Request::Detach { session_id: sid() })),
        ("watch_all", frame(10, Request::WatchAll { enabled: true })),
        (
            "prompt",
            frame(
                11,
                Request::Prompt {
                    session_id: sid(),
                    text: "Fix the failing parser test".into(),
                    images: vec![],
                },
            ),
        ),
        (
            "prompt_with_image",
            frame(
                12,
                Request::Prompt {
                    session_id: sid(),
                    text: "This is what I see".into(),
                    images: vec![image],
                },
            ),
        ),
        (
            "remove_queued",
            frame(
                13,
                Request::RemoveQueued {
                    session_id: sid(),
                    message_id: "msg_user_02".into(),
                },
            ),
        ),
        (
            "shell",
            frame(
                14,
                Request::Shell {
                    session_id: sid(),
                    command: "git status --short".into(),
                },
            ),
        ),
        ("abort", frame(15, Request::Abort { session_id: sid() })),
        (
            "permission_reply",
            frame(
                16,
                Request::PermissionReply {
                    session_id: sid(),
                    call_id: CALL_ID.into(),
                    allow: true,
                    always: false,
                },
            ),
        ),
        (
            "question_reply",
            frame(
                34,
                Request::QuestionReply {
                    session_id: sid(),
                    call_id: CALL_ID.into(),
                    answers: Some(vec![
                        vec!["Exclusive range".into()],
                        vec!["Unit tests".into(), "Clippy".into()],
                    ]),
                },
            ),
        ),
        (
            "question_reply_dismiss",
            frame(
                35,
                Request::QuestionReply {
                    session_id: sid(),
                    call_id: CALL_ID.into(),
                    answers: None,
                },
            ),
        ),
        (
            "set_model",
            frame(
                17,
                Request::SetModel {
                    session_id: sid(),
                    model: model(),
                },
            ),
        ),
        (
            "set_agent",
            frame(
                18,
                Request::SetAgent {
                    session_id: sid(),
                    agent: "plan".into(),
                },
            ),
        ),
        (
            "rename",
            frame(
                19,
                Request::Rename {
                    session_id: sid(),
                    name: "parser-fix-2".into(),
                },
            ),
        ),
        (
            "set_cwd",
            frame(
                20,
                Request::SetCwd {
                    session_id: sid(),
                    path: "~/project/crates/parser".into(),
                },
            ),
        ),
        ("compact", frame(21, Request::Compact { session_id: sid() })),
        (
            "undo",
            frame(
                22,
                Request::Undo {
                    session_id: sid(),
                    message_id: None,
                },
            ),
        ),
        (
            "undo_message",
            frame(
                23,
                Request::Undo {
                    session_id: sid(),
                    message_id: Some("msg_user_01".into()),
                },
            ),
        ),
        ("close", frame(24, Request::Close { session_id: sid() })),
        ("delete", frame(25, Request::Delete { session_id: sid() })),
        (
            "expand_command",
            frame(
                26,
                Request::ExpandCommand {
                    name: "review".into(),
                    args: PARSER_FILE.into(),
                    cwd: PROJECT_DIR.into(),
                },
            ),
        ),
        (
            "list_files",
            frame(
                27,
                Request::ListFiles {
                    cwd: PROJECT_DIR.into(),
                    query: "pars".into(),
                    limit: Some(20),
                },
            ),
        ),
        (
            "set_variant",
            frame(
                28,
                Request::SetVariant {
                    session_id: sid(),
                    variant: Some("low".into()),
                },
            ),
        ),
        (
            "export",
            frame(
                29,
                Request::Export {
                    session_id: sid(),
                    path: "/tmp/parser-fix.md".into(),
                },
            ),
        ),
        (
            "peer_command",
            frame(
                30,
                Request::PeerCommand {
                    session_id: sid(),
                    command: "peers".into(),
                    args: String::new(),
                },
            ),
        ),
        (
            "mcp_status",
            frame(
                31,
                Request::McpStatus {
                    cwd: Some(PROJECT_DIR.into()),
                },
            ),
        ),
        (
            "set_notify",
            frame(
                32,
                Request::SetNotify {
                    kinds: vec![NotifyKind::Permission, NotifyKind::TurnError],
                },
            ),
        ),
        (
            "set_focus",
            frame(
                33,
                Request::SetFocus {
                    focused: true,
                    sessions: vec![sid(), "ses_e5f6a7b8".into()],
                },
            ),
        ),
        (
            "list_dirs",
            frame(
                34,
                Request::ListDirs {
                    path: "~/pro".into(),
                    cwd: Some(PROJECT_DIR.into()),
                    include_files: true,
                },
            ),
        ),
        ("shutdown", frame(35, Request::Shutdown)),
        ("ping", frame(36, Request::Ping)),
        (
            "reload_config",
            frame(
                37,
                Request::ReloadConfig {
                    cwd: Some(PROJECT_DIR.into()),
                },
            ),
        ),
        (
            "get_config_files",
            frame(
                38,
                Request::GetConfigFiles {
                    file: None,
                    cwd: Some(PROJECT_DIR.into()),
                },
            ),
        ),
        (
            "preview_config_reset",
            frame(
                74,
                Request::PreviewConfigReset {
                    file: "ref.json".into(),
                    expected_revision: CONFIG_REVISION.into(),
                    content: "{\"model\":\"p/a\",\"local\":true,\"extra\":false}\n".into(),
                    release_ids: vec![],
                    target: ResetTarget::Items {
                        ids: vec![MODEL_CHANGE_ID.into()],
                        draft_paths: vec![vec!["local".into()]],
                    },
                },
            ),
        ),
        (
            "save_config_file",
            frame(
                39,
                Request::SaveConfigFile {
                    file: "ref.json".into(),
                    content: SAVED_CONFIG.into(),
                    cwd: Some(PROJECT_DIR.into()),
                    expected_revision: Some(CONFIG_REVISION.into()),
                    release_ids: vec![MODEL_CHANGE_ID.into()],
                },
            ),
        ),
        (
            "create_config_file",
            frame(
                40,
                Request::CreateConfigFile {
                    label: Some("Experiment".into()),
                    clone_current: true,
                    content: None,
                    cwd: Some(PROJECT_DIR.into()),
                    file: None,
                    subscription: None,
                },
            ),
        ),
        (
            "select_config_file",
            frame(
                41,
                Request::SelectConfigFile {
                    file: "ref.json.1.bak".into(),
                    cwd: Some(PROJECT_DIR.into()),
                },
            ),
        ),
        (
            "delete_config_file",
            frame(
                42,
                Request::DeleteConfigFile {
                    file: "ref.json.1.bak".into(),
                    cwd: Some(PROJECT_DIR.into()),
                    expected_revision: None,
                },
            ),
        ),
        (
            "set_config_subscription",
            frame(
                70,
                Request::SetConfigSubscription {
                    file: "ref.json".into(),
                    subscription: Some(ConfigSubscriptionInput {
                        name: Some("Team config".into()),
                        url: "https://example.com/ref.json".into(),
                        auto_update: true,
                        interval_minutes: DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES,
                        update_on_startup: Some(true),
                    }),
                    cwd: Some(PROJECT_DIR.into()),
                    expected_revision: Some(CONFIG_REVISION.into()),
                },
            ),
        ),
        (
            "refresh_config_subscription",
            frame(
                71,
                Request::RefreshConfigSubscription {
                    file: "ref.json".into(),
                    cwd: Some(PROJECT_DIR.into()),
                },
            ),
        ),
        (
            "list_binaries",
            frame(
                43,
                Request::ListBinaries {
                    query: "car".into(),
                    limit: Some(20),
                },
            ),
        ),
        (
            "complete_shell",
            frame(
                44,
                Request::CompleteShell {
                    cwd: PROJECT_DIR.into(),
                    line: "git che".into(),
                    cursor: Some(7),
                    limit: Some(50),
                },
            ),
        ),
        (
            "retry_now",
            frame(46, Request::RetryNow { session_id: sid() }),
        ),
        (
            "run_tool_now",
            frame(
                61,
                Request::RunToolNow {
                    session_id: sid(),
                    call_id: Some(CALL_ID.into()),
                },
            ),
        ),
        ("list_groups", frame(47, Request::ListGroups)),
        (
            "stash_all",
            frame(
                48,
                Request::StashAll {
                    name: Some("Parser investigation".into()),
                },
            ),
        ),
        (
            "create_group",
            frame(
                49,
                Request::CreateGroup {
                    name: Some("Parser investigation".into()),
                    session_ids: vec![sid()],
                    stash_live: true,
                },
            ),
        ),
        (
            "rename_group",
            frame(
                50,
                Request::RenameGroup {
                    group_id: "grp_a1b2c3d4".into(),
                    name: "Parser fix".into(),
                },
            ),
        ),
        (
            "set_group_locked",
            frame(
                51,
                Request::SetGroupLocked {
                    group_id: "grp_a1b2c3d4".into(),
                    locked: true,
                },
            ),
        ),
        (
            "delete_group",
            frame(
                52,
                Request::DeleteGroup {
                    group_id: "grp_a1b2c3d4".into(),
                },
            ),
        ),
        (
            "add_to_group",
            frame(
                53,
                Request::AddToGroup {
                    group_id: "grp_a1b2c3d4".into(),
                    session_id: sid(),
                    position: Some(0),
                    stash_live: true,
                },
            ),
        ),
        (
            "move_group_member",
            frame(
                54,
                Request::MoveGroupMember {
                    from_group_id: Some("grp_a1b2c3d4".into()),
                    to_group_id: "grp_e5f6a7b8".into(),
                    session_id: sid(),
                    position: 0,
                    stash_live: true,
                },
            ),
        ),
        (
            "remove_from_group",
            frame(
                55,
                Request::RemoveFromGroup {
                    group_id: "grp_a1b2c3d4".into(),
                    session_id: sid(),
                },
            ),
        ),
        (
            "merge_groups",
            frame(
                56,
                Request::MergeGroups {
                    source_group_id: "grp_e5f6a7b8".into(),
                    target_group_id: "grp_a1b2c3d4".into(),
                },
            ),
        ),
        (
            "restore_group",
            frame(
                57,
                Request::RestoreGroup {
                    group_id: "grp_a1b2c3d4".into(),
                },
            ),
        ),
        (
            "restore_group_member",
            frame(
                58,
                Request::RestoreGroupMember {
                    group_id: "grp_a1b2c3d4".into(),
                    session_id: sid(),
                },
            ),
        ),
        (
            "set_pinned",
            frame(
                59,
                Request::SetPinned {
                    session_id: sid(),
                    pinned: true,
                },
            ),
        ),
        (
            "set_title",
            frame(
                60,
                Request::SetTitle {
                    session_id: sid(),
                    title: "Fix the failing parser test".into(),
                },
            ),
        ),
        (
            "set_goal",
            frame(
                69,
                Request::SetGoal {
                    session_id: sid(),
                    goal: Some(SessionGoal {
                        text: "Keep parser panic-free".into(),
                        files: vec![PARSER_FILE.into()],
                    }),
                },
            ),
        ),
        (
            "resolve_sessions",
            frame(
                62,
                Request::ResolveSessions {
                    queries: vec![sid(), "worker".into(), "ses_missing".into()],
                },
            ),
        ),
        ("get_update_status", frame(63, Request::GetUpdateStatus)),
        (
            "check_update",
            frame(
                64,
                Request::CheckUpdate {
                    force: Some(true),
                    include_prerelease: Some(false),
                },
            ),
        ),
        (
            "list_releases",
            frame(
                65,
                Request::ListReleases {
                    page: Some(1),
                    per_page: Some(10),
                    include_prerelease: Some(false),
                    summary_only: None,
                },
            ),
        ),
        (
            "get_release_notes",
            frame(
                68,
                Request::GetReleaseNotes {
                    tag: "v0.2.7".into(),
                },
            ),
        ),
        (
            "apply_update",
            frame(
                66,
                Request::ApplyUpdate {
                    tag: Some("v0.2.7".into()),
                    include_prerelease: None,
                },
            ),
        ),
        ("ack_updated", frame(67, Request::AckUpdated)),
        (
            "answer_restore",
            frame(73, Request::AnswerRestore { accept: true }),
        ),
    ]
}

fn response(id: u64, result: Value) -> ServerFrame {
    ServerFrame::Response {
        id,
        ok: true,
        result,
        error: None,
        code: None,
    }
}

const IDLE_CANDIDATE_ID: &str = "ses_e5f6a7b8";

fn restore_offer() -> RestoreOffer {
    // Read from disk: open when the server stopped, not live now.
    let stored = SessionInfo {
        closed_at: None,
        ..closed_info()
    };
    let idle = SessionInfo {
        id: IDLE_CANDIDATE_ID.into(),
        name: "docs".into(),
        ..stored.clone()
    };
    RestoreOffer {
        sessions: vec![
            RestoreCandidate {
                info: stored,
                interrupted: true,
            },
            RestoreCandidate {
                info: idle,
                interrupted: false,
            },
        ],
        viewed: Some(SESSION_ID.into()),
    }
}

fn hello_result() -> Value {
    let instance = InstanceInfo {
        pid: 4242,
        port: 41873,
        bind: "127.0.0.1".into(),
        allow_hosts: vec!["127.0.0.1".into(), "::1".into(), "localhost".into()],
        idle_timeout: 0,
        started_at: 1_760_000_000_000,
        version: SAMPLE_SERVER_VERSION.into(),
        token: String::new(),
        observer_token: None,
    };
    let mut instance = serde_json::to_value(instance).expect("instance");
    // The server leaves the token out of the answer.
    instance.as_object_mut().expect("object").remove("token");
    json!({
        "server_version": SAMPLE_SERVER_VERSION,
        "protocol": PROTOCOL_VERSION,
        "instance": instance,
        "cwd": PROJECT_DIR,
        "restore_offer": restore_offer(),
    })
}

fn server_frames() -> Samples<ServerFrame> {
    let image = ImageData::new("image/png", PNG_BASE64);
    vec![
        ("response", response(2, json!({}))),
        (
            "response_error",
            ServerFrame::Response {
                id: 5,
                ok: false,
                result: Value::Null,
                error: Some("Directory does not exist: /home/user/nowhere".into()),
                code: Some(ERR_NOT_FOUND.into()),
            },
        ),
        ("response_hello", response(1, hello_result())),
        (
            "response_get_config",
            response(2, json!({"config": server_config()})),
        ),
        (
            "response_list_sessions",
            response(3, json!({"sessions": [info()]})),
        ),
        (
            "response_list_history",
            response(4, json!({"sessions": [failed_info()], "total": 1})),
        ),
        (
            "response_create_session",
            response(5, json!({"session": info()})),
        ),
        (
            "response_attach",
            response(6, json!({"snapshot": snapshot()})),
        ),
        (
            "response_messages",
            response(
                7,
                json!({"messages": [user_message()], "more_before": false, "start_seq": 0, "end_seq": 1}),
            ),
        ),
        ("response_get_image", response(8, json!({"image": image}))),
        (
            "response_get_goal_file",
            response(
                72,
                json!({
                    "file": GoalFileContent::Text {
                        path: "/home/user/project/docs/plan.md".into(),
                        bytes: 30,
                        text: "# Plan\n\nDetails for the goal.\n".into(),
                    }
                }),
            ),
        ),
        (
            "response_get_goal_file_image",
            response(
                72,
                json!({
                    "file": GoalFileContent::Image {
                        path: "/home/user/project/docs/diagram.png".into(),
                        bytes: 70,
                        image: ImageData {
                            mime: "image/png".into(),
                            data: PNG_BASE64.into(),
                            id: None,
                            size: Some(70),
                        },
                    }
                }),
            ),
        ),
        (
            "response_watch_all",
            response(10, json!({"sessions": [info(), retrying_info()]})),
        ),
        (
            "response_prompt",
            response(11, json!({"queued": true, "message_id": "msg_user_02"})),
        ),
        (
            "response_remove_queued",
            response(
                13,
                json!({"removed": true, "text": "Also check the docs", "images": [NamedImage {
                    image: ImageData::new("image/png", PNG_BASE64),
                    name: Some("screenshot.png".into()),
                }]}),
            ),
        ),
        (
            "response_set_model",
            response(17, json!({"session": info()})),
        ),
        (
            "response_undo",
            response(
                22,
                json!({"text": "Fix the failing parser test", "images": []}),
            ),
        ),
        (
            "response_expand_command",
            response(26, json!({"text": "Review src/parser.rs"})),
        ),
        (
            "response_list_files",
            response(
                27,
                json!({"files": [PARSER_FILE, "src/parser/", "tests/parser.rs"]}),
            ),
        ),
        (
            "response_export",
            response(29, json!({"path": "/tmp/parser-fix.md"})),
        ),
        (
            "response_peer_command",
            response(30, json!({"text": "reviewer  ses_e5f6a7b8  idle"})),
        ),
        (
            "response_mcp_status",
            response(31, json!({"servers": mcp_servers()})),
        ),
        (
            "response_list_dirs",
            response(
                34,
                json!({"path": PROJECT_DIR, "dirs": ["benches", "crates", "docs"], "files": ["Cargo.toml", "README.md"]}),
            ),
        ),
        (
            "response_reload_config",
            response(37, json!({"config": server_config(), "warnings": []})),
        ),
        (
            "response_get_config_files",
            response(
                38,
                serde_json::to_value(config_files_info()).expect("config_files_info"),
            ),
        ),
        (
            "response_preview_config_reset",
            response(
                74,
                json!(ConfigResetPreview {
                    file: "ref.json".into(),
                    revision: CONFIG_REVISION.into(),
                    raw_text: "{\"model\":\"p/b\",\"extra\":false}\n".into(),
                    release_ids: vec![MODEL_CHANGE_ID.into()],
                    changes: vec![ConfigChange {
                        id: None,
                        path: vec!["extra".into()],
                        kind: ChangeKind::Added,
                        blocked: false,
                    }],
                }),
            ),
        ),
        (
            "response_save_config_file",
            response(39, json!(saved_config_files_info())),
        ),
        (
            "response_create_config_file",
            response(
                40,
                serde_json::to_value(config_files_info()).expect("config_files_info"),
            ),
        ),
        (
            "response_select_config_file",
            response(
                41,
                serde_json::to_value(config_files_info()).expect("config_files_info"),
            ),
        ),
        (
            "response_delete_config_file",
            response(
                42,
                serde_json::to_value(config_files_info()).expect("config_files_info"),
            ),
        ),
        (
            "response_set_config_subscription",
            response(
                70,
                serde_json::to_value(config_files_info()).expect("config_files_info"),
            ),
        ),
        (
            "response_refresh_config_subscription",
            response(
                71,
                serde_json::to_value(config_files_info()).expect("config_files_info"),
            ),
        ),
        (
            "response_list_binaries",
            response(
                43,
                json!({"binaries": ["cargo", "cargo-clippy", "cargo-fmt"]}),
            ),
        ),
        (
            "response_complete_shell",
            response(
                44,
                json!({"items": [{"value": "checkout", "description": "Switch branches or restore working tree files"}, {"value": "cherry-pick", "description": "Apply the changes introduced by some existing commits"}]}),
            ),
        ),
        ("response_retry_now", response(46, json!({"retried": true}))),
        ("response_run_tool_now", response(61, json!({"ran": true}))),
        (
            "response_list_groups",
            response(47, json!({"groups": [stash_group()]})),
        ),
        (
            "response_stash_all",
            response(
                48,
                json!({"group": stash_group(), "groups": [stash_group()]}),
            ),
        ),
        (
            "response_create_group",
            response(
                49,
                json!({"group": stash_group(), "groups": [stash_group()]}),
            ),
        ),
        (
            "response_rename_group",
            response(50, json!({"groups": [stash_group()]})),
        ),
        (
            "response_set_group_locked",
            response(51, json!({"groups": [stash_group()]})),
        ),
        ("response_delete_group", response(52, json!({"groups": []}))),
        (
            "response_add_to_group",
            response(53, json!({"groups": [stash_group()]})),
        ),
        (
            "response_move_group_member",
            response(54, json!({"groups": [stash_group()]})),
        ),
        (
            "response_remove_from_group",
            response(55, json!({"groups": [stash_group()]})),
        ),
        (
            "response_merge_groups",
            response(56, json!({"groups": [stash_group()]})),
        ),
        (
            "response_restore_group",
            response(57, json!({"restored_ids": [SESSION_ID], "groups": []})),
        ),
        (
            "response_restore_group_member",
            response(58, json!({"restored": true, "groups": []})),
        ),
        (
            "event",
            ServerFrame::Event {
                session_id: SESSION_ID.into(),
                event: SessionEvent::Delta {
                    message_id: MESSAGE_ID.into(),
                    index: 1,
                    delta: Delta::Text {
                        text: " The loop".into(),
                    },
                },
            },
        ),
        (
            "sessions",
            ServerFrame::Sessions {
                sessions: vec![info(), retrying_info(), failed_info()],
            },
        ),
        (
            "toast",
            ServerFrame::Toast {
                level: ToastLevel::Warn,
                text: "MCP server docs failed to start".into(),
            },
        ),
        (
            "notify",
            ServerFrame::Notify {
                session_id: SESSION_ID.into(),
                notify_kind: NotifyKind::Permission,
                session_title: "Fix the failing parser test".into(),
                detail: Some("edit".into()),
            },
        ),
        (
            "notify_question",
            ServerFrame::Notify {
                session_id: SESSION_ID.into(),
                notify_kind: NotifyKind::Question,
                session_title: "Fix the failing parser test".into(),
                detail: Some("How should the loop bound be fixed?".into()),
            },
        ),
        (
            "notify_turn_done",
            ServerFrame::Notify {
                session_id: SESSION_ID.into(),
                notify_kind: NotifyKind::TurnDone,
                session_title: "Fix the failing parser test".into(),
                detail: None,
            },
        ),
        (
            "notify_turn_error",
            ServerFrame::Notify {
                session_id: SESSION_ID.into(),
                notify_kind: NotifyKind::TurnError,
                session_title: "Fix the failing parser test".into(),
                detail: Some(RATE_LIMIT_ERROR.into()),
            },
        ),
        (
            "config_changed",
            ServerFrame::ConfigChanged {
                warnings: vec!["default_agent \"custom\" not found".into()],
            },
        ),
        (
            "groups_changed",
            ServerFrame::GroupsChanged {
                groups: vec![stash_group()],
            },
        ),
        (
            "history_changed",
            ServerFrame::HistoryChanged {
                change: None,
                total: None,
            },
        ),
        (
            "history_changed_upserted",
            ServerFrame::HistoryChanged {
                change: Some(HistoryChange::Upserted {
                    session: closed_info(),
                }),
                total: Some(1),
            },
        ),
        (
            "history_changed_deleted",
            ServerFrame::HistoryChanged {
                change: Some(HistoryChange::Deleted {
                    session_id: SESSION_ID.into(),
                }),
                total: Some(0),
            },
        ),
        (
            "history_changed_pinned",
            ServerFrame::HistoryChanged {
                change: Some(HistoryChange::Pinned {
                    session: pinned_closed_info(),
                }),
                total: Some(1),
            },
        ),
        (
            "history_changed_reload",
            ServerFrame::HistoryChanged {
                change: Some(HistoryChange::Reload),
                total: Some(1),
            },
        ),
        (
            "response_resolve_sessions",
            response(
                62,
                json!({"resolved": {"ses_a1b2c3d4": SESSION_ID, "ses_missing": null, "worker": SESSION_ID}}),
            ),
        ),
        (
            "response_get_update_status",
            response(63, json!({"status": update_status_info()})),
        ),
        (
            "response_check_update",
            response(64, json!({"status": update_status_info()})),
        ),
        (
            "response_list_releases",
            response(
                65,
                serde_json::to_value(release_list_page()).expect("release_list_page"),
            ),
        ),
        (
            "response_get_release_notes",
            response(68, json!(release_summary())),
        ),
        (
            "response_apply_update",
            response(
                66,
                json!({"status": UpdateStatusInfo {
                    phase: UpdatePhase::Downloading,
                    downloaded_bytes: 1_048_576,
                    total_bytes: Some(8_388_608),
                    ..update_status_info()
                }}),
            ),
        ),
        (
            "response_ack_updated",
            response(67, json!({"status": update_status_info()})),
        ),
        (
            "update_status",
            ServerFrame::UpdateStatus {
                status: update_status_info(),
            },
        ),
        (
            "update_applying",
            ServerFrame::UpdateApplying {
                from_version: "0.2.6".into(),
                to_version: "0.2.7".into(),
                relaunch: true,
            },
        ),
        (
            "restore_offer",
            ServerFrame::RestoreOffer {
                offer: Some(restore_offer()),
                restored_ids: Vec::new(),
            },
        ),
        (
            "restore_offer_cleared",
            ServerFrame::RestoreOffer {
                offer: None,
                restored_ids: vec![SESSION_ID.into()],
            },
        ),
        (
            "response_answer_restore",
            response(
                73,
                json!({
                    "restored_ids": [SESSION_ID],
                    "failed": [{
                        "session_id": IDLE_CANDIDATE_ID,
                        "name": "docs",
                        "error": "Session not found: ses_e5f6a7b8",
                    }],
                }),
            ),
        ),
    ]
}

fn session_events() -> Samples<SessionEvent> {
    let streaming = tool_parts().remove(1).1;
    let done = tool_parts().remove(5).1;
    vec![
        ("info", SessionEvent::Info { info: info() }),
        (
            "info_retrying",
            SessionEvent::Info {
                info: retrying_info(),
            },
        ),
        (
            "info_failed",
            SessionEvent::Info {
                info: failed_info(),
            },
        ),
        (
            "info_waiting_question",
            SessionEvent::Info {
                info: waiting_question_info(),
            },
        ),
        (
            "message",
            SessionEvent::Message {
                message: assistant_message(),
            },
        ),
        (
            "message_user",
            SessionEvent::Message {
                message: user_message(),
            },
        ),
        (
            "message_peer",
            SessionEvent::Message {
                message: peer_message(),
            },
        ),
        (
            "message_instructions",
            SessionEvent::Message {
                message: instructions_message(),
            },
        ),
        (
            "message_error",
            SessionEvent::Message {
                message: failed_message(),
            },
        ),
        (
            "part",
            SessionEvent::Part {
                message_id: MESSAGE_ID.into(),
                index: 2,
                part: streaming,
            },
        ),
        (
            "part_tool_done",
            SessionEvent::Part {
                message_id: MESSAGE_ID.into(),
                index: 2,
                part: done,
            },
        ),
        (
            "delta",
            SessionEvent::Delta {
                message_id: MESSAGE_ID.into(),
                index: 1,
                delta: Delta::Text {
                    text: " runs one step".into(),
                },
            },
        ),
        (
            "delta_tool_input",
            SessionEvent::Delta {
                message_id: MESSAGE_ID.into(),
                index: 2,
                delta: Delta::ToolInput {
                    text: r#"s/parser.rs", "tag": "a1"#.into(),
                },
            },
        ),
        (
            "removed",
            SessionEvent::Removed {
                message_id: "msg_failed_01".into(),
            },
        ),
        (
            "reset",
            SessionEvent::Reset {
                messages: vec![user_message(), assistant_message()],
                more_before: true,
                total_messages: 3,
                start_seq: 1,
                layout_metas: layout_metas(),
                last_compaction_seq: None,
            },
        ),
        (
            "permission",
            SessionEvent::Permission {
                request: permission_request(),
            },
        ),
        (
            "permission_resolved",
            SessionEvent::PermissionResolved {
                call_id: CALL_ID.into(),
            },
        ),
        (
            "question",
            SessionEvent::Question {
                request: question_request(),
            },
        ),
        (
            "question_resolved",
            SessionEvent::QuestionResolved {
                call_id: CALL_ID.into(),
            },
        ),
        (
            "queue",
            SessionEvent::Queue {
                messages: vec![peer_message()],
            },
        ),
        (
            "error",
            SessionEvent::Error {
                text: "Automatic compaction failed: request timed out".into(),
            },
        ),
        (
            "compaction_stream",
            SessionEvent::CompactionStream {
                reset: true,
                text_delta: "Goal: fix the parser".into(),
                reasoning_delta: "Reviewing recent tool outputs".into(),
                model: Some("anthropic/claude-sonnet-4".into()),
                note: Some("Retrying after rate limit".into()),
                done: false,
            },
        ),
        ("closed", SessionEvent::Closed),
    ]
}

fn parts() -> Samples<Part> {
    let mut all = vec![
        ("text", text_part()),
        ("reasoning", reasoning_part()),
        ("image", image_part()),
    ];
    all.extend(tool_parts());
    all
}

fn tool_states() -> Samples<ToolState> {
    vec![
        ("streaming", ToolState::Streaming),
        ("awaiting_permission", ToolState::AwaitingPermission),
        ("delayed", ToolState::Delayed),
        ("running", ToolState::Running),
        ("done", ToolState::Done),
        ("error", ToolState::Error),
        ("denied", ToolState::Denied),
        ("cancelled", ToolState::Cancelled),
    ]
}

fn deltas() -> Samples<Delta> {
    vec![
        (
            "text",
            Delta::Text {
                text: " runs one step".into(),
            },
        ),
        (
            "reasoning",
            Delta::Reasoning {
                text: " so the range is".into(),
            },
        ),
        (
            "tool_input",
            Delta::ToolInput {
                text: r#"s/parser.rs", "tag": "a1"#.into(),
            },
        ),
    ]
}

fn add<T: Serialize>(tree: &mut Tree, dir: &str, samples: Samples<T>) {
    for (name, value) in samples {
        let mut text = serde_json::to_string_pretty(&value).expect("serialize sample");
        text.push('\n');
        tree.insert(format!("{dir}/{name}.json"), text);
    }
}

/// Shared Markdown destinations before URL normalization or policy checks.
fn markdown_images() -> Value {
    json!([
        {
            "name": "digest",
            "markdown": "![x](abc)",
            "sources": ["abc"]
        },
        {
            "name": "cn",
            "markdown": "![图](./图片/学校.jpg) ![](/home/zzk/图片/学校.jpg) ![](file:///home/zzk/图片/学校.jpg)",
            "sources": ["./图片/学校.jpg", "/home/zzk/图片/学校.jpg", "file:///home/zzk/图片/学校.jpg"]
        },
        {
            "name": "escape",
            "markdown": "![x](<./图 片/a%20b.png> \"标题\") ![](./a\\(1\\).webp)",
            "sources": ["./图 片/a%20b.png", "./a(1).webp"]
        },
        {
            "name": "wrapped",
            "markdown": "[![图](https://img.example/a?x=1&amp;y=2)](https://page.example/)",
            "sources": ["https://img.example/a?x=1&y=2"]
        },
        {
            "name": "refs",
            "markdown": "![说明][r] ![r][] ![r]\n\n[r]: ./图.gif",
            "sources": ["./图.gif", "./图.gif", "./图.gif"]
        },
        {
            "name": "table",
            "markdown": "|图|\n|---|\n|![图](pic.png)|",
            "sources": ["pic.png"]
        },
        {
            "name": "none",
            "markdown": "[图片预览](https://img.example/a) `![x](code.jpg)` <img src=x> ![未定义][no]",
            "sources": []
        }
    ])
}

fn expected() -> Tree {
    let mut tree = Tree::new();
    add(&mut tree, REQUEST_DIR, requests());
    add(&mut tree, SERVER_FRAME_DIR, server_frames());
    add(&mut tree, SESSION_EVENT_DIR, session_events());
    add(&mut tree, PART_DIR, parts());
    add(&mut tree, TOOL_STATE_DIR, tool_states());
    add(&mut tree, DELTA_DIR, deltas());
    let images = serde_json::to_string_pretty(&markdown_images()).expect("serialize destinations");
    tree.insert("markdown-images.json".into(), format!("{images}\n"));
    tree
}

#[test]
fn fixtures_are_up_to_date() {
    sync(&fixtures_dir(), &expected(), "Fixtures");
}

/// Every fixture of `dir` parses as `T` and serializes back to the same JSON.
fn check_roundtrip<T: Serialize + DeserializeOwned>(dir: &str) {
    let tree = read_tree(&fixtures_dir().join(dir));
    assert!(!tree.is_empty(), "no fixtures in {dir}");
    for (name, text) in tree {
        let value: Value = serde_json::from_str(&text).expect("valid JSON");
        let typed: T = serde_json::from_value(value.clone())
            .unwrap_or_else(|e| panic!("{dir}/{name} does not parse: {e}"));
        let back = serde_json::to_value(&typed).expect("serialize");
        assert_eq!(back, value, "{dir}/{name} changes when parsed and written");
    }
}

#[test]
fn fixtures_parse_as_their_types() {
    check_roundtrip::<ClientFrame>(REQUEST_DIR);
    check_roundtrip::<ServerFrame>(SERVER_FRAME_DIR);
    check_roundtrip::<SessionEvent>(SESSION_EVENT_DIR);
    check_roundtrip::<Part>(PART_DIR);
    check_roundtrip::<ToolState>(TOOL_STATE_DIR);
    check_roundtrip::<Delta>(DELTA_DIR);
}

/// Every declared variant has a fixture, and each file is named after its variant.
/// `tag` is the JSON field that names the variant; `None` for a plain string enum.
fn check_variants(dir: &str, tag: Option<&str>, declared: Vec<String>) {
    let mut seen = BTreeSet::new();
    for (path, text) in read_tree(&fixtures_dir().join(dir)) {
        let value: Value = serde_json::from_str(&text).expect("valid JSON");
        let variant = match tag {
            Some(tag) => value[tag].as_str().expect("tag field").to_string(),
            None => value.as_str().expect("string enum").to_string(),
        };
        let stem = path.trim_end_matches(".json");
        let named_after_variant = stem == variant || stem.starts_with(&format!("{variant}_"));
        assert!(named_after_variant, "{dir}/{path} holds variant {variant}");
        seen.insert(variant);
    }
    let declared: BTreeSet<String> = declared.into_iter().collect();
    assert!(!declared.is_empty(), "no variants declared for {dir}");
    assert_eq!(
        seen, declared,
        "variants without fixtures (right) or unknown (left) in {dir}"
    );
}

#[test]
fn every_variant_has_a_fixture() {
    check_variants(REQUEST_DIR, Some("op"), declared_variants::<Request>("op"));
    check_variants(
        SERVER_FRAME_DIR,
        Some("kind"),
        declared_variants::<ServerFrame>("kind"),
    );
    check_variants(
        SESSION_EVENT_DIR,
        Some("type"),
        declared_variants::<SessionEvent>("type"),
    );
    check_variants(PART_DIR, Some("type"), declared_variants::<Part>("type"));
    check_variants(TOOL_STATE_DIR, None, declared_literals::<ToolState>());
    check_variants(DELTA_DIR, Some("type"), declared_variants::<Delta>("type"));
}

#[test]
fn list_history_filter_roundtrip() {
    let legacy = json!({
        "id": 4,
        "op": "list_history",
        "cwd": "/home/user/project",
        "limit": 50
    });
    let parsed_legacy: ClientFrame = serde_json::from_value(legacy.clone()).expect("legacy parses");
    assert_eq!(
        serde_json::to_value(&parsed_legacy).expect("legacy serializes"),
        legacy
    );

    let filtered = frame(
        44,
        Request::ListHistory {
            cwd: Some(PROJECT_DIR.into()),
            limit: Some(25),
            offset: Some(50),
            exclude_live: Some(true),
            creator: Some("user".into()),
            query: Some("parser".into()),
        },
    );
    let encoded = serde_json::to_string(&filtered).expect("filtered serializes");
    let decoded: ClientFrame = serde_json::from_str(&encoded).expect("filtered parses");
    match decoded.req {
        Request::ListHistory {
            cwd,
            limit,
            offset,
            exclude_live,
            creator,
            query,
        } => {
            assert_eq!(cwd.as_deref(), Some(PROJECT_DIR));
            assert_eq!(limit, Some(25));
            assert_eq!(offset, Some(50));
            assert_eq!(exclude_live, Some(true));
            assert_eq!(creator.as_deref(), Some("user"));
            assert_eq!(query.as_deref(), Some("parser"));
        }
        other => panic!("not list_history: {other:?}"),
    }
}
