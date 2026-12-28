//! Representative protocol values used for the fixtures. Built from the real types, so a change
//! of a type breaks the build or the fixtures test instead of silently drifting.

use crate::*;
use serde_json::{Value, json};

/// 2025-10-09 08:53:20 UTC.
const T0: i64 = 1_760_000_000_000;
const SECOND: i64 = 1000;

/// Working directory of the sample session.
pub const PROJECT_DIR: &str = "/home/user/project";
/// Agent of the sample session.
pub const AGENT: &str = "build";
/// File the sample tool calls work on.
pub const PARSER_FILE: &str = "src/parser.rs";
/// Provider error shown in the sample message and session.
pub const RATE_LIMIT_ERROR: &str = "429 Too Many Requests: rate limit exceeded";
pub const SESSION_ID: &str = "ses_a1b2c3d4";
pub const MESSAGE_ID: &str = "msg_0f1e2d3c";
pub const CALL_ID: &str = "call_9x8y7z";
pub const CONFIG_REVISION: &str = "rev-1";
pub const MODEL_CHANGE_ID: &str = "change-1";
pub const SAVED_CONFIG: &str =
    "{\n  \"$name\": \"Work\",\n  \"model\": \"anthropic/claude-sonnet-4\"\n}\n";

pub fn model() -> ModelRef {
    ModelRef {
        provider: "anthropic".into(),
        model: "claude-sonnet-4".into(),
        variant: Some("high".into()),
    }
}

pub fn context() -> ContextUsage {
    ContextUsage {
        used: 42_000,
        max: 200_000,
        recommend: 150_000,
        auto: 180_000,
    }
}

pub fn todos() -> Vec<Todo> {
    let todo = |content: &str, status| Todo {
        content: content.into(),
        status,
    };
    vec![
        todo("Reproduce the failing test", TodoStatus::Completed),
        todo("Fix the off-by-one in parse_items", TodoStatus::InProgress),
        todo("Add a regression test", TodoStatus::Pending),
        todo("Update the changelog", TodoStatus::Cancelled),
    ]
}

pub fn info() -> SessionInfo {
    SessionInfo {
        id: SESSION_ID.into(),
        name: "parser-fix".into(),
        title: "Fix the failing parser test".into(),
        agent: AGENT.into(),
        model: model(),
        cwd: PROJECT_DIR.into(),
        created_at: T0,
        updated_at: T0 + 90 * SECOND,
        status: SessionStatus::Busy,
        attached: 1,
        live: true,
        parent: None,
        must_report: false,
        context: context(),
        todos: todos(),
        busy_since: Some(T0 + 60 * SECOND),
        last_error: None,
        pinned_at: None,
        closed_at: None,
        goal: None,
    }
}

pub fn text_part() -> Part {
    Part::Text {
        text: "The loop runs one step too far.\n\n```rust\nfor i in 0..items.len() {\n    let item = &items[i];\n}\n```".into(),
        time: T0 + 10 * SECOND,
    }
}

pub fn reasoning_part() -> Part {
    Part::Reasoning {
        text: "The test fails with an index out of bounds, so the range is probably inclusive."
            .into(),
        time: T0 + 5 * SECOND,
        time_end: Some(T0 + 9 * SECOND),
        provider_data: Some(json!({"signature": "EqQBCkYIAxgC"})),
    }
}

pub fn image_stub() -> ImageData {
    ImageData {
        mime: "image/png".into(),
        data: String::new(),
        id: Some(image_id(MESSAGE_ID, 1, 0)),
        size: Some(48_213),
    }
}

pub fn image_part() -> Part {
    Part::Image {
        image: image_stub(),
        name: Some("screenshot.png".into()),
    }
}

/// A tool part with the fields every sample shares; scenarios override some of them.
pub struct ToolSample {
    pub name: &'static str,
    pub purpose: &'static str,
    pub input: Value,
    pub raw_input: String,
    pub state: ToolState,
    pub output: Option<String>,
    pub meta: Option<Value>,
    pub images: Vec<ImageData>,
    pub finished: bool,
    pub run_at: Option<i64>,
}

impl ToolSample {
    pub fn new(name: &'static str, state: ToolState) -> Self {
        ToolSample {
            name,
            purpose: "",
            input: Value::Null,
            raw_input: String::new(),
            state,
            output: None,
            meta: None,
            images: Vec::new(),
            finished: false,
            run_at: None,
        }
    }

    pub fn part(self) -> Part {
        Part::Tool {
            call_id: CALL_ID.into(),
            name: self.name.into(),
            purpose: self.purpose.into(),
            input: self.input,
            raw_input: self.raw_input,
            state: self.state,
            output: self.output,
            meta: self.meta,
            images: self.images,
            time: T0 + 20 * SECOND,
            time_end: self.finished.then_some(T0 + 22 * SECOND),
            run_at: self.run_at,
            provider_data: None,
        }
    }
}

const EDIT_PURPOSE: &str = "Fix the off-by-one in parse_items";
const EDIT_RAW: &str = r#"{"purpose": "Fix the off-by-one in parse_items", "path": "src/parser.rs", "tag": "a1f3", "edits": [{"op":"replace","start":42,"end":42,"lines":["    for i in 0..items.len() {"]}]}"#;
const EDIT_DIFF: &str = "--- a/src/parser.rs\n+++ b/src/parser.rs\n@@ -40,5 +40,5 @@\n fn parse_items(items: &[Item]) -> Result<Vec<Out>> {\n     let mut out = Vec::new();\n-    for i in 0..=items.len() {\n+    for i in 0..items.len() {\n         let item = &items[i];\n";

pub fn edit_input() -> Value {
    json!({
        "path": PARSER_FILE,
        "tag": "a1f3",
        "edits": [{"op": "replace", "start": 42, "end": 42, "lines": ["    for i in 0..items.len() {"]}],
    })
}

fn edit(state: ToolState) -> ToolSample {
    ToolSample {
        purpose: EDIT_PURPOSE,
        input: edit_input(),
        raw_input: EDIT_RAW.into(),
        ..ToolSample::new("edit", state)
    }
}

fn bash(state: ToolState) -> ToolSample {
    ToolSample {
        purpose: "Run the parser tests",
        input: json!({"command": "cargo test -p parser", "timeout": 120}),
        raw_input:
            r#"{"purpose":"Run the parser tests","command":"cargo test -p parser","timeout":120}"#
                .into(),
        ..ToolSample::new("bash", state)
    }
}

/// Tool parts in every state and with the kinds of `output` / `meta` the tools produce.
/// The name is the fixture file name.
pub fn tool_parts() -> Vec<(&'static str, Part)> {
    let streaming = ToolSample {
        raw_input: r#"{"purpose": "Fix the off-by-one in parse_items", "path": "src/pars"#.into(),
        ..ToolSample::new("edit", ToolState::Streaming)
    };
    let awaiting = edit(ToolState::AwaitingPermission);
    let delayed = ToolSample {
        run_at: Some(T0 + 25 * SECOND),
        ..bash(ToolState::Delayed)
    };
    let running = ToolSample {
        meta: Some(json!({"live_output": "   Compiling parser v0.3.1\n"})),
        ..bash(ToolState::Running)
    };
    let done_edit = ToolSample {
        output: Some(
            "Edited src/parser.rs [src/parser.rs#b7c2]\n  42 |     for i in 0..items.len() {"
                .into(),
        ),
        meta: Some(
            json!({"path": "/home/user/project/src/parser.rs", "diff": EDIT_DIFF, "added": 1, "removed": 1}),
        ),
        finished: true,
        ..edit(ToolState::Done)
    };
    let done_edit_warnings = ToolSample {
        output: Some(
            "Edited src/parser.rs [src/parser.rs#b7c2]\n  42 |     for i in 0..items.len() {\n\nWarnings:\nRecovered: file changed since read; line numbers remapped."
                .into(),
        ),
        meta: Some(
            json!({
                "path": "/home/user/project/src/parser.rs",
                "diff": EDIT_DIFF,
                "added": 1,
                "removed": 1,
                "warnings": ["Recovered: file changed since read; line numbers remapped."],
            }),
        ),
        finished: true,
        ..edit(ToolState::Done)
    };
    let done_bash = ToolSample {
        output: Some("running 12 tests\ntest result: ok. 12 passed; 0 failed\n".into()),
        meta: Some(
            json!({"exit_code": 0, "duration_ms": 4210, "truncated": false, "output_path": null, "timed_out": false, "cancelled": false}),
        ),
        finished: true,
        ..bash(ToolState::Done)
    };
    let error = ToolSample {
        purpose: "Read the parser",
        input: json!({"path": "src/lib"}),
        raw_input: r#"{"purpose":"Read the parser","path":"src/lib"}"#.into(),
        output: Some("Path not found: src/lib\nDid you mean src/?".into()),
        finished: true,
        ..ToolSample::new("read", ToolState::Error)
    };
    let denied = ToolSample {
        output: Some("The user denied this tool call.".into()),
        finished: true,
        ..edit(ToolState::Denied)
    };
    let cancelled = ToolSample {
        output: Some("Cancelled by user.".into()),
        finished: true,
        ..bash(ToolState::Cancelled)
    };
    let with_image = ToolSample {
        purpose: "Look at the screenshot",
        input: json!({"path": "screenshot.png"}),
        raw_input: r#"{"purpose":"Look at the screenshot","path":"screenshot.png"}"#.into(),
        output: Some("Image: screenshot.png (image/png, 47.1 KB)".into()),
        meta: Some(json!({"path": "/home/user/project/screenshot.png", "image": true})),
        images: vec![ImageData {
            id: Some(image_id(MESSAGE_ID, 3, 0)),
            ..image_stub()
        }],
        finished: true,
        ..ToolSample::new("read", ToolState::Done)
    };
    let todo = ToolSample {
        purpose: "Track the plan",
        input: json!({"todos": todos().iter().map(|t| json!({"content": t.content, "status": t.status})).collect::<Vec<_>>()}),
        output: Some("Todo list updated.".into()),
        finished: true,
        ..ToolSample::new("todo", ToolState::Done)
    };
    vec![
        ("tool", edit(ToolState::Running).part()),
        ("tool_streaming", streaming.part()),
        ("tool_awaiting_permission", awaiting.part()),
        ("tool_delayed", delayed.part()),
        ("tool_running", running.part()),
        ("tool_done_edit_diff", done_edit.part()),
        ("tool_done_edit_warnings", done_edit_warnings.part()),
        ("tool_done_bash", done_bash.part()),
        ("tool_error", error.part()),
        ("tool_denied", denied.part()),
        ("tool_cancelled", cancelled.part()),
        ("tool_with_image", with_image.part()),
        ("tool_todo", todo.part()),
    ]
}

pub fn permission_request() -> PermissionRequest {
    PermissionRequest {
        session_id: SESSION_ID.into(),
        message_id: MESSAGE_ID.into(),
        call_id: CALL_ID.into(),
        tool: "edit".into(),
        purpose: EDIT_PURPOSE.into(),
        input: edit_input(),
        time: T0 + 21 * SECOND,
        preview: Some(EditPreview {
            diff: EDIT_DIFF.into(),
            added: 1,
            removed: 1,
            truncated: false,
        }),
    }
}

/// Two questions: a single choice with a default and a multiple choice without custom answers.
pub fn question_request() -> QuestionRequest {
    let option = |label: &str, description: &str, default: bool| QuestionOption {
        label: label.into(),
        description: description.into(),
        default,
    };
    QuestionRequest {
        session_id: SESSION_ID.into(),
        message_id: MESSAGE_ID.into(),
        call_id: CALL_ID.into(),
        questions: vec![
            Question {
                question: "How should the loop bound be fixed?".into(),
                header: "Loop bound".into(),
                options: vec![
                    option("Exclusive range", "Use `0..items.len()`", true),
                    option("Iterator", "Use `items.iter()` instead of indexing", false),
                ],
                multiple: false,
                custom: true,
            },
            Question {
                question: "Which checks should run afterwards?".into(),
                header: "Checks".into(),
                options: vec![
                    option("Unit tests", "cargo test", true),
                    option("Clippy", "cargo clippy", false),
                ],
                multiple: true,
                custom: false,
            },
        ],
        time: T0 + 22 * SECOND,
    }
}

fn message(id: &str, role: Role, source: MessageSource, parts: Vec<Part>) -> Message {
    Message {
        id: id.into(),
        role,
        time: T0 + 2 * SECOND,
        time_end: None,
        source,
        parts,
        model: None,
        agent: None,
        usage: None,
        error: None,
        goal_context: None,
    }
}

/// A prompt typed by the user, with a pasted image (as a stub).
pub fn user_message() -> Message {
    let text = Part::Text {
        text: "The parser test fails, please fix it. This is what I see:".into(),
        time: T0,
    };
    message(
        "msg_user_01",
        Role::User,
        MessageSource::Human,
        vec![text, image_part()],
    )
}

pub fn peer_message() -> Message {
    let source = MessageSource::Peer {
        from_id: "ses_e5f6a7b8".into(),
        from_name: "reviewer".into(),
        msg_id: "peer_77aa".into(),
    };
    let text = Part::Text {
        text: "Please also check the benchmark in benches/parse.rs.".into(),
        time: T0 + 30 * SECOND,
    };
    message("msg_peer_01", Role::User, source, vec![text])
}

pub fn instructions_message() -> Message {
    let source = MessageSource::Instructions {
        paths: vec!["/home/user/project/src/AGENTS.md".into()],
    };
    let text = Part::Text {
        text: "Loaded directory instructions for files read in this turn:\n<instructions path=\"/home/user/project/src/AGENTS.md\">\nKeep parser functions pure.\n</instructions>".into(),
        time: T0 + 30 * SECOND,
    };
    message("msg_instr_01", Role::User, source, vec![text])
}

/// A finished assistant message: reasoning, text and a tool call that is still running.
pub fn assistant_message() -> Message {
    Message {
        time_end: Some(T0 + 22 * SECOND),
        model: Some(model()),
        agent: Some(AGENT.into()),
        usage: Some(Usage {
            input: 1200,
            output: 340,
            cache_read: 38_000,
            cache_write: 2500,
            reasoning: 120,
        }),
        ..message(
            MESSAGE_ID,
            Role::Assistant,
            MessageSource::Human,
            vec![reasoning_part(), text_part(), tool_parts().remove(0).1],
        )
    }
}

/// Assistant message whose turn ended with a final error.
pub fn failed_message() -> Message {
    Message {
        time_end: Some(T0 + 40 * SECOND),
        error: Some(RATE_LIMIT_ERROR.into()),
        model: Some(model()),
        agent: Some(AGENT.into()),
        ..message(
            "msg_failed_01",
            Role::Assistant,
            MessageSource::Human,
            vec![],
        )
    }
}

pub fn layout_metas() -> Vec<MessageLayoutMeta> {
    vec![MessageLayoutMeta {
        seq: 0,
        id: "msg_older_00".into(),
        role: Role::User,
        source_kind: "human".into(),
        has_error: false,
        parts: vec![PartLayoutMeta {
            kind: "text".into(),
            chars: 42,
            lines: 2,
            code_blocks: 0,
            code_lines: 0,
            tables: 0,
            tool: None,
            tool_lines: 0,
            width: None,
            height: None,
        }],
    }]
}

pub fn snapshot() -> SessionSnapshot {
    SessionSnapshot {
        info: info(),
        messages: vec![user_message(), assistant_message()],
        more_before: true,
        total_messages: 3,
        start_seq: 1,
        layout_metas: layout_metas(),
        last_compaction_seq: None,
        pending_permissions: vec![permission_request()],
        pending_questions: vec![question_request()],
        queued: vec![peer_message()],
    }
}

pub fn retrying_info() -> SessionInfo {
    SessionInfo {
        status: SessionStatus::Retrying {
            attempt: 2,
            next_at: T0 + 100 * SECOND,
            error: "529 Overloaded".into(),
        },
        ..info()
    }
}

pub fn waiting_question_info() -> SessionInfo {
    SessionInfo {
        status: SessionStatus::WaitingQuestion,
        ..info()
    }
}

pub fn failed_info() -> SessionInfo {
    SessionInfo {
        status: SessionStatus::Idle,
        busy_since: None,
        last_error: Some(RATE_LIMIT_ERROR.into()),
        ..info()
    }
}

pub fn closed_info() -> SessionInfo {
    SessionInfo {
        status: SessionStatus::Idle,
        attached: 0,
        live: false,
        busy_since: None,
        closed_at: Some(T0 + 95 * SECOND),
        ..info()
    }
}

pub fn pinned_closed_info() -> SessionInfo {
    SessionInfo {
        pinned_at: Some(T0 + 96 * SECOND),
        ..closed_info()
    }
}

pub fn server_config() -> ServerConfigInfo {
    let agent = |name: &str, description: &str, color: Option<&str>| AgentInfo {
        name: name.into(),
        description: description.into(),
        model: None,
        creatable: true,
        can_spawn: name == AGENT,
        color: color.map(str::to_string),
    };
    ServerConfigInfo {
        agents: vec![
            agent(AGENT, "Writes and changes code", Some("#3b82f6")),
            agent("plan", "Reads and plans, never edits", None),
        ],
        default_agent: AGENT.into(),
        models: vec![ModelInfo {
            provider: "anthropic".into(),
            provider_name: "Anthropic".into(),
            id: "claude-sonnet-4".into(),
            name: "Claude Sonnet 4".into(),
            context: 200_000,
            output: 64_000,
            images: true,
            reasoning: true,
            variants: vec!["low".into(), "medium".into(), "high".into()],
        }],
        commands: vec![CommandInfo {
            name: "review".into(),
            description: "Review the current changes".into(),
            source: "config".into(),
        }],
        mcp: vec![("github".into(), "connected (12 tools)".into())],
        tui: Value::Null,
        warnings: vec![],
    }
}

pub fn config_files_info() -> ConfigFilesInfo {
    let parsed = json!({
        "$name": "Work",
        "model": "anthropic/claude-sonnet-4",
        "provider": {
            "anthropic": {
                "options": { "apiKey": "{env:ANTHROPIC_API_KEY}" }
            }
        }
    });
    let mut raw_text = serde_json::to_string_pretty(&parsed).expect("serialize config");
    raw_text.push('\n');
    ConfigFilesInfo {
        config_dir: "/home/user/.config/ref".into(),
        files: vec![
            ConfigFileEntry {
                file: "ref.json".into(),
                active: true,
                exists: true,
                label: Some("Work".into()),
                summary: "1 provider · anthropic/claude-sonnet-4".into(),
                modified_at: T0 + 60 * SECOND,
                size: raw_text.len() as u64,
                is_external: false,
                subscription: Some(ConfigSubscription {
                    name: Some("Team config".into()),
                    url: "https://example.com/ref.json".into(),
                    auto_update: true,
                    interval_minutes: DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES,
                    update_on_startup: true,
                    last_checked_at: Some(T0 + 60 * SECOND),
                    last_updated_at: Some(T0 + 60 * SECOND),
                    last_error: None,
                }),
            },
            ConfigFileEntry {
                file: "ref.json.1.bak".into(),
                active: false,
                exists: true,
                label: None,
                summary: "2 providers · openai/gpt-5".into(),
                modified_at: T0,
                size: 312,
                is_external: false,
                subscription: None,
            },
        ],
        selected_file: "ref.json".into(),
        raw_text,
        parsed,
        parse_error: None,
        env_status: std::collections::BTreeMap::from([("ANTHROPIC_API_KEY".into(), true)]),
        has_jsonc_override: false,
        env_config_override: None,
        project_overrides: vec!["/home/user/project/.ref/ref.json".into()],
        warnings: vec![],
        subscription_edits: Some(SubscriptionEdits {
            revision: CONFIG_REVISION.into(),
            status: EditStatus::Ready,
            changes: vec![ConfigChange {
                id: Some(MODEL_CHANGE_ID.into()),
                path: vec!["model".into()],
                kind: ChangeKind::Set,
                blocked: false,
            }],
        }),
    }
}

/// The save releases the model pin and deletes the provider block, keeping the binding.
pub fn saved_config_files_info() -> ConfigFilesInfo {
    let mut info = config_files_info();
    info.raw_text = SAVED_CONFIG.into();
    info.parsed = serde_json::from_str(SAVED_CONFIG).expect("saved config");
    info.env_status.clear();
    info.files[0].size = SAVED_CONFIG.len() as u64;
    info.files[0].summary = "anthropic/claude-sonnet-4".into();
    info.subscription_edits = Some(SubscriptionEdits {
        revision: "rev-2".into(),
        status: EditStatus::Ready,
        changes: vec![ConfigChange {
            id: Some("change-2".into()),
            path: vec!["provider".into()],
            kind: ChangeKind::Removed,
            blocked: false,
        }],
    });
    info
}

pub fn mcp_servers() -> Vec<McpServerStatus> {
    vec![
        McpServerStatus {
            name: "github".into(),
            status: "connected".into(),
            error: None,
            tools: vec!["github_search_issues".into(), "github_get_pr".into()],
        },
        McpServerStatus {
            name: "docs".into(),
            status: "failed".into(),
            error: Some("spawn docs-mcp: No such file or directory".into()),
            tools: vec![],
        },
    ]
}

pub fn stash_group() -> StashGroup {
    StashGroup {
        id: "grp_a1b2c3d4".into(),
        name: "Parser investigation".into(),
        locked: false,
        created_at: T0,
        updated_at: T0 + 95 * SECOND,
        members: vec![StashMember {
            session_id: SESSION_ID.into(),
            position: 0,
            info: failed_info(),
        }],
    }
}

pub fn update_status_info() -> UpdateStatusInfo {
    UpdateStatusInfo {
        current_version: "0.2.6".into(),
        is_release_build: true,
        release_target: Some("x86_64-unknown-linux-gnu".into()),
        latest_version: Some("0.2.7".into()),
        latest_tag: Some("v0.2.7".into()),
        latest_url: Some("https://github.com/GDNDZZK/ref/releases/tag/v0.2.7".into()),
        latest_prerelease: false,
        has_update: true,
        can_apply_update: true,
        cannot_apply_reason: None,
        phase: UpdatePhase::Idle,
        downloaded_bytes: 0,
        total_bytes: None,
        error: None,
        checked_at: Some(T0 + 120 * SECOND),
        just_updated_from: None,
    }
}

pub fn release_summary() -> ReleaseSummary {
    ReleaseSummary {
        tag: "v0.2.7".into(),
        name: "v0.2.7".into(),
        body: "### Highlights\n- Built-in updater and proxy support.".into(),
        published_at: "2026-03-01T12:00:00Z".into(),
        html_url: "https://github.com/GDNDZZK/ref/releases/tag/v0.2.7".into(),
        prerelease: false,
        is_current: false,
        has_matching_asset: true,
    }
}

pub fn release_list_page() -> ReleaseListPage {
    ReleaseListPage {
        releases: vec![
            release_summary(),
            ReleaseSummary {
                tag: "v0.2.6".into(),
                name: "v0.2.6".into(),
                body: "### Highlights\n- Initial release notes.".into(),
                published_at: "2026-02-15T08:30:00Z".into(),
                html_url: "https://github.com/GDNDZZK/ref/releases/tag/v0.2.6".into(),
                prerelease: false,
                is_current: true,
                has_matching_asset: true,
            },
        ],
        page: 1,
        next_page: Some(2),
        has_more: true,
        include_prerelease: false,
    }
}
