//! Tool list sent to the model (fixed order, `purpose` injected into every schema) and
//! dispatch of a single tool call to builtin / harness / peer / MCP implementations.

use crate::hub::Hub;
use crate::mcp::McpServer;
use crate::session::Session;
use ref_config::Config;
use ref_llm::ToolDef;
use ref_proto::{ReleaseListPage, ReleaseSummary, Todo, TodoStatus, UpdatePhase, UpdateStatusInfo};
use ref_tools::ToolOutput;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Key of the argument every tool call carries to say why it is made.
pub(crate) const PURPOSE_KEY: &str = "purpose";

const PURPOSE_DESC: &str =
    "Short sentence explaining why you call this tool (in the user's language).";

/// Name of the builtin shell tool.
pub(crate) const BASH: &str = "bash";

/// Names of the harness tools.
pub(crate) const CONTEXT_WINDOW: &str = "context_window";
pub(crate) const TODO: &str = ref_proto::TOOL_TODO;
pub(crate) const COMPACT_CONTEXT: &str = "compact_context";
pub(crate) const RELOAD_CONFIG: &str = "reload_config";
pub(crate) const MCP_STATUS: &str = "mcp_status";
pub(crate) const REF_UPDATE: &str = "ref_update";

const REF_UPDATE_DESC: &str = "Manage ref updates: inspect update status (`status`), check GitHub for updates (`check`), browse paginated releases (`releases`), read complete release notes/changelog for any version via `action=\"notes\"`, and install an update (`apply`). CRITICAL: Never call `action=\"apply\"` without first showing the target version and key release notes to the user and obtaining explicit user confirmation.";
const REF_UPDATE_ACTIONS: [&str; 5] = ["status", "check", "releases", "notes", "apply"];
const REF_UPDATE_DEFAULT_PER_PAGE: u32 = 10;
const REF_UPDATE_MAX_PER_PAGE: u32 = 30;
const RELEASE_SNIPPET_MAX_CHARS: usize = 160;

/// Longest tool name providers accept.
const MAX_TOOL_NAME_CHARS: usize = 64;

/// Max MCP text output returned to the model.
const MCP_MAX_BYTES: usize = 50 * 1024;

#[derive(Clone)]
pub enum Kind {
    Builtin,
    Harness,
    Peer,
    Spawn,
    Mcp {
        server: Arc<McpServer>,
        tool: String,
    },
}

#[derive(Clone)]
pub struct Entry {
    pub def: ToolDef,
    pub kind: Kind,
}

/// Inserts the required `purpose` property as the FIRST property of a JSON schema.
pub(crate) fn with_purpose(schema: &Value) -> Value {
    let mut obj = schema.as_object().cloned().unwrap_or_default();
    obj.entry("type").or_insert_with(|| json!("object"));
    let mut props = Map::new();
    props.insert(
        PURPOSE_KEY.into(),
        json!({"type": "string", "description": PURPOSE_DESC}),
    );
    if let Some(Value::Object(p)) = obj.get("properties") {
        for (k, v) in p {
            if k != PURPOSE_KEY {
                props.insert(k.clone(), v.clone());
            }
        }
    }
    let mut required = vec![json!(PURPOSE_KEY)];
    if let Some(Value::Array(r)) = obj.get("required") {
        required.extend(
            r.iter()
                .filter(|x| x.as_str() != Some(PURPOSE_KEY))
                .cloned(),
        );
    }
    // Rebuild with a stable key order: type, properties, required, then the rest.
    let mut out = Map::new();
    out.insert(
        "type".into(),
        obj.remove("type").expect("type was inserted above"),
    );
    obj.remove("properties");
    obj.remove("required");
    out.insert("properties".into(), Value::Object(props));
    out.insert("required".into(), Value::Array(required));
    for (k, v) in obj {
        out.insert(k, v);
    }
    Value::Object(out)
}

/// `<server>_<tool>` with chars outside `[A-Za-z0-9_-]` replaced by `_`, max `MAX_TOOL_NAME_CHARS`.
pub(crate) fn mcp_tool_name(server: &str, tool: &str) -> String {
    let raw = format!("{server}_{tool}");
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(MAX_TOOL_NAME_CHARS)
        .collect()
}

pub(crate) fn def(name: &str, description: &str, params: Value) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        parameters: with_purpose(&params),
    }
}

fn harness_defs() -> Vec<ToolDef> {
    vec![
        def(
            CONTEXT_WINDOW,
            "Show context window usage (used / max tokens) plus recommended and automatic compaction thresholds.",
            json!({"type": "object", "properties": {
                "session": {"type": "string", "description": "Live session name or id (default: current)."}
            }}),
        ),
        def(
            TODO,
            "Maintain a todo list for multi-step work (skip for trivial tasks). Each call replaces the full list; update statuses promptly and add follow-ups.",
            json!({"type": "object", "properties": {
                "todos": {"type": "array", "description": "Full updated todo list.", "items": {
                    "type": "object",
                    "properties": {
                        "content": {"type": "string", "description": "Short imperative task."},
                        "status": {"type": "string", "enum": TodoStatus::ALL.map(TodoStatus::as_str)}
                    },
                    "required": ["content", "status"]
                }}
            }, "required": ["todos"]}),
        ),
        def(
            COMPACT_CONTEXT,
            "Replace conversation history with `summary` when context is large (`context_window`) or stale. Include everything needed to continue: goals, constraints, decisions, current state, files touched, and next steps.",
            json!({"type": "object", "properties": {
                "summary": {"type": "string", "description": "Self-contained summary replacing prior history."}
            }, "required": ["summary"]}),
        ),
        def(
            RELOAD_CONFIG,
            "Reload ref.json and project configs for all live sessions, reconcile MCP servers, and return effective config summary and warnings.",
            json!({"type": "object", "properties": {}}),
        ),
        def(
            MCP_STATUS,
            "Show status, errors, and exposed tool names for all configured MCP servers in this session.",
            json!({"type": "object", "properties": {}}),
        ),
        def(
            REF_UPDATE,
            REF_UPDATE_DESC,
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": REF_UPDATE_ACTIONS,
                        "description": "Operation: 'status' (cached update state), 'check' (query GitHub for latest release), 'releases' (list paginated releases), 'notes' (read complete release notes for a tag or current/latest version), or 'apply' (download and install an update; requires prior explicit user confirmation)."
                    },
                    "tag": {
                        "type": "string",
                        "description": "Release version tag (e.g. 'v0.2.7-rc.7' or '0.2.6'; leading 'v' optional). Used by 'notes' (omit for current version or latest release) and 'apply' (omit for latest release)."
                    },
                    "force": {
                        "type": "boolean",
                        "description": "Bypass the 6-hour check cooldown when action is 'check' (default: true)."
                    },
                    "include_prerelease": {
                        "type": "boolean",
                        "description": "Include pre-release versions. For 'releases' and 'notes', defaults to true on pre-release builds else update.prerelease from config; for 'check' and 'apply', defaults to update.prerelease from config."
                    },
                    "page": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "1-based page number for action='releases' (default: 1)."
                    },
                    "per_page": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": REF_UPDATE_MAX_PER_PAGE,
                        "description": "Number of releases per page for action='releases' (default: 10, clamped to 1..=30)."
                    },
                    "include_body": {
                        "type": "boolean",
                        "description": "Include full release notes body for every entry in action='releases' (default: false; use action='notes' for one version's full release notes)."
                    }
                },
                "required": ["action"]
            }),
        ),
        crate::question::definition(),
    ]
}

/// Full tool list for a session in fixed order.
pub(crate) fn assemble(cfg: &Config, agent: &str, mcp: &[Arc<McpServer>]) -> Vec<Entry> {
    let mut out = Vec::new();
    let push = |d: ToolDef, kind: Kind, out: &mut Vec<Entry>| {
        if !cfg.tool_disabled(agent, &d.name) && !out.iter().any(|e: &Entry| e.def.name == d.name) {
            out.push(Entry { def: d, kind });
        }
    };
    for s in ref_tools::specs() {
        push(
            def(s.name, &s.description, s.parameters),
            Kind::Builtin,
            &mut out,
        );
    }
    for d in harness_defs() {
        push(d, Kind::Harness, &mut out);
    }
    for d in crate::peers::peer_defs() {
        push(d, Kind::Peer, &mut out);
    }
    if cfg.agents.get(agent).is_some_and(|a| a.can_spawn) {
        for d in crate::peers::spawn_defs() {
            push(d, Kind::Spawn, &mut out);
        }
    }
    let mut mcp_entries = Vec::new();
    for server in mcp {
        for t in server.tools() {
            let name = mcp_tool_name(&server.name, &t.name);
            let desc = if t.description.trim().is_empty() {
                format!("MCP tool {} from server {}", t.name, server.name)
            } else {
                t.description.clone()
            };
            mcp_entries.push(Entry {
                def: ToolDef {
                    name,
                    description: desc,
                    parameters: with_purpose(&t.input_schema),
                },
                kind: Kind::Mcp {
                    server: server.clone(),
                    tool: t.name.clone(),
                },
            });
        }
    }
    mcp_entries.sort_by(|a, b| a.def.name.cmp(&b.def.name));
    for e in mcp_entries {
        push(e.def, e.kind, &mut out);
    }
    out
}

/// Permission subject for a call.
pub(crate) fn subject(tool: &str, input: &Value) -> String {
    let get = |k: &str| {
        input
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match tool {
        "bash" => get("command"),
        "read" | "edit" | "write" | "delete" | "grep" | "find" => get("path"),
        "webfetch" => get("url"),
        REF_UPDATE => get("action"),
        _ => String::new(),
    }
}

pub type OutputSink = Option<Arc<dyn Fn(&str) + Send + Sync>>;

/// Execute one tool call (permission / delay already handled by the engine).
pub(crate) async fn dispatch(
    hub: Arc<Hub>,
    s: Arc<Session>,
    kind: Kind,
    name: String,
    input: Value,
    cancel: CancellationToken,
    on_output: OutputSink,
) -> ToolOutput {
    match kind {
        Kind::Builtin => {
            let (cwd, resize_images, proxy) = {
                let st = s.lock();
                (
                    st.info.cwd.clone(),
                    st.cfg.images_auto_resize,
                    st.cfg.proxy.clone(),
                )
            };
            let ctx = ref_tools::ToolCtx {
                cwd: cwd.into(),
                store: s.hashes.clone(),
                cancel,
                on_output,
                resize_images,
                proxy,
            };
            ref_tools::execute(&name, input, &ctx).await
        }
        Kind::Harness => harness(&hub, &s, &name, &input).await,
        Kind::Peer | Kind::Spawn => crate::peers::run(&hub, &s, &name, &input).await,
        Kind::Mcp { server, tool } => {
            let Some(client) = server.client() else {
                return ToolOutput::err(format!("MCP server {} is not connected.", server.name));
            };
            match client.call_tool(&tool, input, &cancel).await {
                Ok(r) => {
                    let mut text = r.text;
                    if text.len() > MCP_MAX_BYTES {
                        let total = text.len();
                        text = crate::util::truncate_middle(&text, MCP_MAX_BYTES);
                        text.push_str(&format!("\n\n[Output truncated: {total} bytes total.]"));
                    }
                    ToolOutput {
                        text,
                        images: r.images,
                        meta: None,
                        is_error: r.is_error,
                    }
                }
                Err(e) => ToolOutput::err(format!("MCP error: {e:#}")),
            }
        }
    }
}

/// Dry-run diff preview for a pending built-in `edit`/`write` permission request.
pub(crate) async fn preview(
    s: &Arc<Session>,
    name: &str,
    input: &Value,
    cancel: &CancellationToken,
) -> Option<ref_proto::EditPreview> {
    let (cwd, resize_images, proxy) = {
        let st = s.lock();
        (
            st.info.cwd.clone(),
            st.cfg.images_auto_resize,
            st.cfg.proxy.clone(),
        )
    };
    let ctx = ref_tools::ToolCtx {
        cwd: cwd.into(),
        store: s.hashes.clone(),
        cancel: cancel.clone(),
        on_output: None,
        resize_images,
        proxy,
    };
    ref_tools::preview(name, input.clone(), &ctx).await
}
/// The string field `key` of a tool input, trimmed.
fn str_field<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str).map(str::trim)
}

async fn harness(hub: &Arc<Hub>, s: &Arc<Session>, name: &str, input: &Value) -> ToolOutput {
    match name {
        CONTEXT_WINDOW => context_window_tool(hub, s, input),
        TODO => todo_tool(hub, s, input),
        COMPACT_CONTEXT => compact_context_tool(s, input),
        RELOAD_CONFIG => reload_config_tool(hub, s).await,
        MCP_STATUS => mcp_status_tool(hub, s),
        REF_UPDATE => ref_update_tool(hub, s, input).await,
        _ => ToolOutput::err(format!("Unknown tool: {name}")),
    }
}

fn context_window_tool(hub: &Arc<Hub>, s: &Arc<Session>, input: &Value) -> ToolOutput {
    let target = match str_field(input, "session").filter(|x| !x.is_empty()) {
        Some(q) => match crate::peers::resolve(hub, q, None) {
            Ok(t) => t,
            Err(e) => return ToolOutput::err(e),
        },
        None => s.clone(),
    };
    let info = target.info();
    let c = info.context;
    let pct = |n: u64| {
        if c.max > 0 {
            n as f64 * 100.0 / c.max as f64
        } else {
            0.0
        }
    };
    ToolOutput::ok(format!(
        "Context window for \"{}\": used {} tokens of {} ({:.0}%). Recommended compaction at {} tokens ({:.0}%). Automatic compaction at {} tokens.",
        info.name,
        c.used,
        c.max,
        pct(c.used),
        c.recommend,
        pct(c.recommend),
        c.auto
    ))
}

fn todo_tool(hub: &Arc<Hub>, s: &Arc<Session>, input: &Value) -> ToolOutput {
    let Some(items) = input.get("todos").and_then(Value::as_array) else {
        return ToolOutput::err("Error: `todos` must be an array of {content, status}.");
    };
    let mut todos = Vec::with_capacity(items.len());
    for (i, it) in items.iter().enumerate() {
        let content = str_field(it, "content").unwrap_or("");
        if content.is_empty() {
            return ToolOutput::err(format!(
                "Error: todos[{i}].content must be a non-empty string."
            ));
        }
        let Some(word) = it.get("status").and_then(Value::as_str) else {
            return ToolOutput::err(format!(
                "Error: todos[{i}].status is missing; use {}.",
                status_names()
            ));
        };
        let Ok(status) = serde_json::from_value::<TodoStatus>(json!(word)) else {
            return ToolOutput::err(format!(
                "Error: todos[{i}].status {word:?} is invalid; use {}.",
                status_names()
            ));
        };
        todos.push(Todo {
            content: content.to_string(),
            status,
        });
    }
    let text = format_todos(&todos);
    {
        let mut st = s.lock();
        st.info.todos = todos;
        hub.emit_info(&st);
    }
    ToolOutput::ok(text)
}

fn compact_context_tool(s: &Arc<Session>, input: &Value) -> ToolOutput {
    let summary = str_field(input, "summary").unwrap_or("").to_string();
    if summary.is_empty() {
        return ToolOutput::err("Error: summary must not be empty.");
    }
    s.lock().pending_compact = Some(summary);
    ToolOutput::ok("After this batch of tool calls your context will be replaced by your summary.")
}

async fn reload_config_tool(hub: &Arc<Hub>, s: &Arc<Session>) -> ToolOutput {
    let cwd = s.lock().info.cwd.clone();
    let warnings = match crate::ops::reload_all(hub, Some(&cwd)).await {
        Ok(w) => w,
        Err(e) => return ToolOutput::err(format!("Reload failed: {e}")),
    };
    let cfg = s.lock().cfg.clone();
    let model = cfg
        .model
        .as_ref()
        .map_or_else(|| "none".to_string(), ref_proto::ModelRef::key);
    let providers: Vec<&str> = cfg.providers.keys().map(String::as_str).collect();
    let providers_text = if providers.is_empty() {
        "none".to_string()
    } else {
        providers.join(", ")
    };
    let agents: Vec<&str> = cfg
        .agents
        .values()
        .filter(|a| !a.hidden)
        .map(|a| a.name.as_str())
        .collect();
    let agents_text = if agents.is_empty() {
        "none".to_string()
    } else {
        agents.join(", ")
    };
    let mcp_lines = hub.mcp.status_lines(&cfg);
    let mcp_text = if mcp_lines.is_empty() {
        "none".to_string()
    } else {
        mcp_lines
            .iter()
            .map(|(name, status)| format!("{name} ({status})"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!(
        "Config reloaded.\ndefault_agent: {}\nmodel: {model}\nproviders ({}): {providers_text}\nagents ({}): {agents_text}\nmcp ({}): {mcp_text}\n",
        cfg.default_agent,
        providers.len(),
        agents.len(),
        mcp_lines.len(),
    );
    if warnings.is_empty() {
        out.push_str("warnings: none");
    } else {
        out.push_str("warnings:");
        for w in &warnings {
            out.push_str(&format!("\n- {w}"));
        }
    }
    ToolOutput::ok(out)
}

fn mcp_status_tool(hub: &Arc<Hub>, s: &Arc<Session>) -> ToolOutput {
    let cfg = s.lock().cfg.clone();
    let statuses = hub.mcp.status(&cfg);
    if statuses.is_empty() {
        return ToolOutput::ok("No MCP servers configured.");
    }
    let mut lines = Vec::new();
    for st in statuses {
        let mut head = format!("- {}: {}", st.name, st.status);
        if let Some(err) = &st.error {
            head.push_str(&format!(": {err}"));
        }
        lines.push(head);
        if !st.tools.is_empty() {
            lines.push(format!("  tools: {}", st.tools.join(", ")));
        }
    }
    ToolOutput::ok(lines.join("\n"))
}

fn opt_str<'a>(input: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim()).filter(|v| !v.is_empty())),
        Some(_) => Err(format!("Error: `{key}` must be a string.")),
    }
}

fn opt_bool(input: &Value, key: &str) -> Result<Option<bool>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("Error: `{key}` must be a boolean.")),
    }
}

fn opt_u32(input: &Value, key: &str) -> Result<Option<u32>, String> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| format!("Error: `{key}` must be a non-negative integer.")),
        Some(_) => Err(format!("Error: `{key}` must be a non-negative integer.")),
    }
}

async fn ref_update_tool(hub: &Arc<Hub>, s: &Arc<Session>, input: &Value) -> ToolOutput {
    let action = match opt_str(input, "action") {
        Ok(Some(a)) => a,
        Ok(None) => {
            return ToolOutput::err(format!(
                "Error: `action` is required; use {}.",
                REF_UPDATE_ACTIONS.join(", ")
            ));
        }
        Err(e) => return ToolOutput::err(e),
    };
    let tag = match opt_str(input, "tag") {
        Ok(v) => v,
        Err(e) => return ToolOutput::err(e),
    };
    let force = match opt_bool(input, "force") {
        Ok(v) => v,
        Err(e) => return ToolOutput::err(e),
    };
    let include_prerelease = match opt_bool(input, "include_prerelease") {
        Ok(v) => v,
        Err(e) => return ToolOutput::err(e),
    };
    let page = match opt_u32(input, "page") {
        Ok(v) => v,
        Err(e) => return ToolOutput::err(e),
    };
    let per_page = match opt_u32(input, "per_page") {
        Ok(v) => v,
        Err(e) => return ToolOutput::err(e),
    };
    let include_body = match opt_bool(input, "include_body") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return ToolOutput::err(e),
    };

    let (cwd, cfg) = {
        let st = s.lock();
        (st.info.cwd.clone(), st.cfg.clone())
    };

    match action {
        "status" => ToolOutput::ok(format_update_status(&hub.update.status_for(true))),
        "check" => {
            match hub
                .update
                .check_update(hub, &cwd, force.unwrap_or(true), include_prerelease, true)
                .await
            {
                Ok(status) => {
                    let text = format_update_status(&status);
                    if status.phase == UpdatePhase::Error {
                        ToolOutput::err(text)
                    } else {
                        ToolOutput::ok(text)
                    }
                }
                Err(e) => ToolOutput::err(format!("Update check failed: {e}")),
            }
        }
        "releases" => {
            let page = page.unwrap_or(1).max(1);
            let per_page = per_page
                .unwrap_or(REF_UPDATE_DEFAULT_PER_PAGE)
                .clamp(1, REF_UPDATE_MAX_PER_PAGE);
            let include_pre = include_prerelease.unwrap_or_else(|| {
                crate::update::default_include_prerelease(
                    ref_proto::APP_VERSION,
                    cfg.update.prerelease,
                )
            });
            match hub
                .update
                .list_releases(hub, &cwd, Some(page), Some(per_page), Some(include_pre))
                .await
            {
                Ok(list) => ToolOutput::ok(format_release_list(&list, include_body)),
                Err(e) => ToolOutput::err(format!("Failed to list releases: {e}")),
            }
        }
        "notes" => {
            let include_pre = include_prerelease.unwrap_or_else(|| {
                crate::update::default_include_prerelease(
                    ref_proto::APP_VERSION,
                    cfg.update.prerelease,
                )
            });
            match hub
                .update
                .release_notes(hub, &cwd, tag, Some(include_pre))
                .await
            {
                Ok(release) => ToolOutput::ok(format_release_notes(&release)),
                Err(e) => ToolOutput::err(format!("Failed to fetch release notes: {e}")),
            }
        }
        "apply" => {
            match hub
                .update
                .apply_update(hub, &cwd, tag.map(str::to_string), include_prerelease)
                .await
            {
                Ok(status) => {
                    let lead = if status.phase == UpdatePhase::Downloading
                        && status.downloaded_bytes == 0
                    {
                        "Update started. The server and connected local clients will restart once installation completes."
                    } else {
                        "Update is already in progress."
                    };
                    ToolOutput::ok(format!("{lead}\n{}", format_update_status(&status)))
                }
                Err(e) => ToolOutput::err(format!("Cannot apply update: {e}")),
            }
        }
        other => ToolOutput::err(format!(
            "Error: unknown action {other:?}; use {}.",
            REF_UPDATE_ACTIONS.join(", ")
        )),
    }
}

fn update_phase_name(phase: UpdatePhase) -> &'static str {
    match phase {
        UpdatePhase::Idle => "idle",
        UpdatePhase::Checking => "checking",
        UpdatePhase::Downloading => "downloading",
        UpdatePhase::Verifying => "verifying",
        UpdatePhase::Extracting => "extracting",
        UpdatePhase::Applying => "applying",
        UpdatePhase::Error => "error",
    }
}

fn format_update_status(st: &UpdateStatusInfo) -> String {
    let build_type = if st.is_release_build {
        "release"
    } else {
        "dev"
    };
    let release_target = st.release_target.as_deref().unwrap_or("none");
    let mut lines = vec![
        format!("current_version: {}", st.current_version),
        format!("build_type: {build_type}"),
        format!("release_target: {release_target}"),
        format!("phase: {}", update_phase_name(st.phase)),
    ];
    if st.downloaded_bytes > 0 || st.total_bytes.is_some() {
        let progress = match st.total_bytes {
            Some(total) if total > 0 => {
                let pct = st.downloaded_bytes as f64 * 100.0 / total as f64;
                format!("{}/{total} bytes ({pct:.0}%)", st.downloaded_bytes)
            }
            _ => format!("{} bytes", st.downloaded_bytes),
        };
        lines.push(format!("progress: {progress}"));
    }
    lines.push(format!("has_update: {}", st.has_update));
    lines.push(format!("can_apply_update: {}", st.can_apply_update));
    if let Some(reason) = &st.cannot_apply_reason {
        lines.push(format!("cannot_apply_reason: {reason}"));
    }
    if let Some(tag) = &st.latest_tag {
        let version = st.latest_version.as_deref().unwrap_or(tag.as_str());
        let channel = if st.latest_prerelease {
            "pre-release"
        } else {
            "stable"
        };
        lines.push(format!("latest_version: {version}"));
        lines.push(format!("latest_tag: {tag}"));
        lines.push(format!("latest_channel: {channel}"));
        if let Some(url) = st.latest_url.as_deref().filter(|u| !u.is_empty()) {
            lines.push(format!("latest_url: {url}"));
        }
    } else {
        lines.push("latest_release: none".to_string());
    }
    let checked_at = st
        .checked_at
        .map_or_else(|| "never".to_string(), |ts| ts.to_string());
    lines.push(format!("checked_at_ms: {checked_at}"));
    if let Some(from) = &st.just_updated_from {
        lines.push(format!("just_updated_from: {from}"));
    }
    if let Some(err) = &st.error {
        lines.push(format!("error: {err}"));
    }
    lines.join("\n")
}

fn first_line_snippet(body: &str, max_chars: usize) -> Option<String> {
    let line = body.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut chars = line.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        Some(format!("{prefix}…"))
    } else {
        Some(prefix)
    }
}

fn format_release_list(list: &ReleaseListPage, include_body: bool) -> String {
    let next_page = list
        .next_page
        .map_or_else(|| "none".to_string(), |n| n.to_string());
    let mut lines = vec![format!(
        "Releases (page: {}, include_prerelease: {}, count: {}, has_more: {}, next_page: {next_page})",
        list.page,
        list.include_prerelease,
        list.releases.len(),
        list.has_more,
    )];
    if list.releases.is_empty() {
        lines.push("No releases found on this page.".to_string());
        return lines.join("\n");
    }
    for r in &list.releases {
        let channel = if r.prerelease {
            "pre-release"
        } else {
            "stable"
        };
        let current = if r.is_current { " [current]" } else { "" };
        let published = if r.published_at.is_empty() {
            "unknown"
        } else {
            r.published_at.as_str()
        };
        lines.push(format!("- {}{current} ({channel})", r.tag));
        lines.push(format!("  name: {}", r.name));
        lines.push(format!("  published_at: {published}"));
        lines.push(format!("  has_matching_asset: {}", r.has_matching_asset));
        if !r.html_url.is_empty() {
            lines.push(format!("  url: {}", r.html_url));
        }
        if include_body {
            let body = r.body.trim_end();
            if body.trim().is_empty() {
                lines.push("  notes: (none)".to_string());
            } else {
                lines.push("  notes:".to_string());
                for line in body.lines() {
                    lines.push(format!("    {line}"));
                }
            }
        } else if let Some(snippet) = first_line_snippet(&r.body, RELEASE_SNIPPET_MAX_CHARS) {
            lines.push(format!("  summary: {snippet}"));
            lines.push(format!(
                "  (use action=\"notes\" with tag=\"{}\" for full release notes)",
                r.tag
            ));
        } else {
            lines.push("  notes: (none)".to_string());
        }
    }
    lines.join("\n")
}

fn format_release_notes(r: &ReleaseSummary) -> String {
    let channel = if r.prerelease {
        "pre-release"
    } else {
        "stable"
    };
    let published = if r.published_at.is_empty() {
        "unknown"
    } else {
        r.published_at.as_str()
    };
    let body = if r.body.trim().is_empty() {
        "(No release notes provided.)"
    } else {
        r.body.trim_end()
    };
    format!(
        "title: {}\ntag: {}\nchannel: {channel}\npublished_at: {published}\nis_current: {}\nhas_matching_asset: {}\nhtml_url: {}\n\n{body}",
        r.name, r.tag, r.is_current, r.has_matching_asset, r.html_url
    )
}

/// The todo statuses as prose: "pending, in_progress, completed or cancelled".
fn status_names() -> String {
    let names: Vec<&str> = TodoStatus::ALL.iter().map(|s| s.as_str()).collect();
    match names.split_last() {
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// Formatted `[ ]` / `[~]` / `[x]` / `[-]` lines for a non-empty todo list.
pub(crate) fn format_todo_items(todos: &[Todo]) -> String {
    let mut out = String::new();
    for t in todos {
        let mark = match t.status {
            TodoStatus::Pending => "[ ]",
            TodoStatus::InProgress => "[~]",
            TodoStatus::Completed => "[x]",
            TodoStatus::Cancelled => "[-]",
        };
        out.push_str(&format!("{mark} {}\n", t.content));
    }
    out.trim_end().to_string()
}

/// Text echoed to the model after a `todo` update.
fn format_todos(todos: &[Todo]) -> String {
    if todos.is_empty() {
        return "Todo list cleared.".into();
    }
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    format!(
        "Todo list updated ({done}/{} completed):\n{}",
        todos.len(),
        format_todo_items(todos)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purpose_first() {
        let s = with_purpose(
            &json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false}),
        );
        let keys: Vec<&String> = s["properties"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["purpose", "path"]);
        assert_eq!(s["required"], json!(["purpose", "path"]));
        assert_eq!(s["additionalProperties"], json!(false));
        let e = with_purpose(&json!({}));
        assert_eq!(e["required"], json!(["purpose"]));
    }

    #[test]
    fn mcp_names() {
        assert_eq!(mcp_tool_name("my server", "do.it"), "my_server_do_it");
        assert_eq!(mcp_tool_name("s", &"x".repeat(100)).len(), 64);
    }

    #[test]
    fn order_and_spawn_gating() {
        let mut cfg = Config::default();
        cfg.agents.insert(
            "a".into(),
            ref_config::AgentConfig {
                name: "a".into(),
                can_spawn: true,
                ..Default::default()
            },
        );
        cfg.agents.insert(
            "b".into(),
            ref_config::AgentConfig {
                name: "b".into(),
                ..Default::default()
            },
        );
        let a: Vec<String> = assemble(&cfg, "a", &[])
            .into_iter()
            .map(|e| e.def.name)
            .collect();
        let b: Vec<String> = assemble(&cfg, "b", &[])
            .into_iter()
            .map(|e| e.def.name)
            .collect();
        assert_eq!(
            &a[..7],
            ["read", "edit", "write", "delete", "grep", "find", "bash"]
        );
        assert!(a.contains(&"create_session".to_string()));
        assert!(!b.contains(&"create_session".to_string()));
        assert!(a.contains(&"resume_session".to_string()));
        assert!(!b.contains(&"resume_session".to_string()));
        assert!(b.contains(&"send_message".to_string()));
    }

    #[tokio::test]
    async fn todo_missing_status_returns_error() {
        let dir = std::env::temp_dir().join(format!("ref-toolset-todo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        let hub = Arc::new(Hub::new(opts));
        let s = Arc::new(Session::new(
            ref_proto::SessionInfo {
                id: "ses_test".into(),
                name: "test".into(),
                title: String::new(),
                agent: "build".into(),
                model: ref_proto::ModelRef::default(),
                cwd: "/tmp".into(),
                created_at: 0,
                updated_at: 0,
                status: ref_proto::SessionStatus::Idle,
                attached: 0,
                live: true,
                parent: None,
                must_report: false,
                context: Default::default(),
                todos: Vec::new(),
                busy_since: None,
                last_error: None,
                pinned_at: None,
                closed_at: None,
            },
            Vec::new(),
            Arc::new(Config::default()),
            false,
            false,
        ));
        let out = todo_tool(&hub, &s, &json!({"todos": [{"content": "step 1"}]}));
        assert!(out.is_error, "{}", out.text);
        assert!(
            out.text.contains("todos[0].status is missing"),
            "{}",
            out.text
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_session(id: &str, agent: &str, cwd: &str, cfg: Config) -> Arc<Session> {
        Session::new(
            ref_proto::SessionInfo {
                id: id.into(),
                name: id.into(),
                title: String::new(),
                agent: agent.into(),
                model: ref_proto::ModelRef::default(),
                cwd: cwd.into(),
                created_at: 0,
                updated_at: 0,
                status: ref_proto::SessionStatus::Idle,
                attached: 0,
                live: true,
                parent: None,
                must_report: false,
                context: Default::default(),
                todos: Vec::new(),
                busy_since: None,
                last_error: None,
                pinned_at: None,
                closed_at: None,
            },
            Vec::new(),
            Arc::new(cfg),
            false,
            false,
        )
    }

    #[test]
    fn ref_agent_gets_restricted_harness_tools_only_by_default() {
        let dir =
            std::env::temp_dir().join(format!("ref-toolset-cfg-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = ref_config::load_in(None, &[], Some(&dir), &dir, &|_| None);
        let entries = |agent: &str| assemble(&cfg, agent, &[]);
        let names = |agent: &str| -> Vec<String> {
            entries(agent).into_iter().map(|e| e.def.name).collect()
        };
        let ref_entries = entries("ref");
        let ref_tools: Vec<String> = ref_entries.iter().map(|e| e.def.name.clone()).collect();
        assert!(ref_tools.contains(&RELOAD_CONFIG.to_string()));
        assert!(ref_tools.contains(&MCP_STATUS.to_string()));
        assert!(ref_tools.contains(&REF_UPDATE.to_string()));
        let update_def = ref_entries
            .iter()
            .find(|e| e.def.name == REF_UPDATE)
            .expect("ref_update registered for ref");
        assert!(update_def.def.description.contains("action=\"apply\""));
        assert!(update_def.def.description.contains("action=\"notes\""));
        assert_eq!(
            update_def.def.parameters["required"],
            json!(["purpose", "action"])
        );
        assert_eq!(
            update_def.def.parameters["properties"]["action"]["enum"],
            json!(["status", "check", "releases", "notes", "apply"])
        );
        for other in ["build", "plan", "explore", "general"] {
            let tools = names(other);
            assert!(!tools.contains(&RELOAD_CONFIG.to_string()), "{other}");
            assert!(!tools.contains(&MCP_STATUS.to_string()), "{other}");
            assert!(!tools.contains(&REF_UPDATE.to_string()), "{other}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reload_config_tool_reloads_disk_changes_and_reports_warnings() {
        let dir =
            std::env::temp_dir().join(format!("ref-toolset-reload-{}", crate::util::random_hex(8)));
        let work = dir.join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("ref.json"), r#"{"default_agent": "build"}"#).unwrap();

        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        let root = work.clone();
        opts.config_loader =
            Arc::new(move |cwd| ref_config::load_in(None, &[], Some(&root), cwd, &|_| None));
        let hub = Hub::new(opts);
        let init_cfg = hub.load_config(&work);
        assert_eq!(init_cfg.default_agent, "build");
        let s = test_session("ses_reload", "ref", &work.to_string_lossy(), init_cfg);
        hub.insert_session(s.clone());

        std::fs::write(
            work.join("ref.json"),
            r#"{"default_agent": "plan", "permission": {"bash": "maybe"}}"#,
        )
        .unwrap();

        let out = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            RELOAD_CONFIG.into(),
            json!({}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!out.is_error, "{}", out.text);
        assert!(out.text.contains("Config reloaded."), "{}", out.text);
        assert!(out.text.contains("default_agent: plan"), "{}", out.text);
        assert!(out.text.contains("warnings:\n- "), "{}", out.text);
        assert!(out.text.contains("maybe"), "{}", out.text);
        assert_eq!(s.lock().cfg.default_agent, "plan");

        drop(s);
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn mcp_status_tool_reports_empty_and_disabled_servers() {
        let dir =
            std::env::temp_dir().join(format!("ref-toolset-mcp-{}", crate::util::random_hex(8)));
        let _ = std::fs::remove_dir_all(&dir);
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        let hub = Hub::new(opts);
        let s = test_session("ses_mcp", "ref", "/tmp", Config::default());

        let empty = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            MCP_STATUS.into(),
            json!({}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!empty.is_error, "{}", empty.text);
        assert_eq!(empty.text, "No MCP servers configured.");

        let mut cfg = Config::default();
        cfg.mcp.insert(
            "disabled_srv".into(),
            ref_config::McpConfig::Local {
                command: vec!["echo".into()],
                environment: Default::default(),
                cwd: None,
                enabled: false,
                timeout_ms: None,
            },
        );
        s.lock().cfg = Arc::new(cfg);

        let with_disabled = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            MCP_STATUS.into(),
            json!({}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!with_disabled.is_error, "{}", with_disabled.text);
        assert!(
            with_disabled.text.contains("- disabled_srv: disabled"),
            "{}",
            with_disabled.text
        );

        drop(s);
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ref_update_formatting_and_subject() {
        assert_eq!(subject(REF_UPDATE, &json!({"action": "apply"})), "apply");
        let page = ReleaseListPage {
            releases: vec![ReleaseSummary {
                tag: "v0.2.7".into(),
                name: "Ref 0.2.7".into(),
                body: "第一行更新说明\n第二行详细内容".into(),
                published_at: "2026-04-01T00:00:00Z".into(),
                html_url: "https://github.com/GDNDZZK/ref/releases/tag/v0.2.7".into(),
                prerelease: false,
                is_current: true,
                has_matching_asset: true,
            }],
            page: 1,
            next_page: Some(2),
            has_more: true,
            include_prerelease: false,
        };
        let brief = format_release_list(&page, false);
        assert!(brief.contains("page: 1"), "{brief}");
        assert!(brief.contains("has_more: true"), "{brief}");
        assert!(brief.contains("next_page: 2"), "{brief}");
        assert!(brief.contains("- v0.2.7 [current] (stable)"), "{brief}");
        assert!(brief.contains("name: Ref 0.2.7"), "{brief}");
        assert!(brief.contains("has_matching_asset: true"), "{brief}");
        assert!(brief.contains("summary: 第一行更新说明"), "{brief}");
        assert!(!brief.contains("第二行详细内容"), "{brief}");
        assert!(brief.contains("action=\"notes\""), "{brief}");

        let full = format_release_list(&page, true);
        assert!(full.contains("第一行更新说明"), "{full}");
        assert!(full.contains("第二行详细内容"), "{full}");

        let empty = format_release_list(
            &ReleaseListPage {
                releases: Vec::new(),
                page: 2,
                next_page: None,
                has_more: false,
                include_prerelease: true,
            },
            false,
        );
        assert!(empty.contains("No releases found on this page."), "{empty}");
        assert!(empty.contains("next_page: none"), "{empty}");

        let truncated = first_line_snippet(&"中".repeat(20), 5).unwrap();
        assert_eq!(truncated, "中中中中中…");
    }

    #[tokio::test]
    async fn ref_update_status_validation_and_apply_guard() {
        let dir = std::env::temp_dir().join(format!(
            "ref-toolset-update-val-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.is_mock = true;
        opts.state_dir = Some(dir.join("state"));
        let hub = Hub::new(opts);
        let s = test_session("ses_upd", "ref", "/tmp", Config::default());

        let status = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "status"}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!status.is_error, "{}", status.text);
        assert!(status.text.contains("current_version: "), "{}", status.text);
        assert!(status.text.contains("build_type: "), "{}", status.text);
        assert!(status.text.contains("release_target: "), "{}", status.text);
        assert!(status.text.contains("phase: idle"), "{}", status.text);
        assert!(status.text.contains("has_update: false"), "{}", status.text);
        assert!(
            status.text.contains("can_apply_update: false"),
            "{}",
            status.text
        );
        assert!(
            status
                .text
                .contains("cannot_apply_reason: Disabled in mock mode"),
            "{}",
            status.text
        );

        for bad in [
            json!({}),
            json!({"action": "invalid"}),
            json!({"action": 123}),
            json!({"action": "check", "force": "yes"}),
            json!({"action": "releases", "page": -1}),
            json!({"action": "releases", "per_page": "ten"}),
            json!({"action": "releases", "include_body": 1}),
            json!({"action": "notes", "tag": 42}),
        ] {
            let out = dispatch(
                hub.clone(),
                s.clone(),
                Kind::Harness,
                REF_UPDATE.into(),
                bad.clone(),
                CancellationToken::new(),
                None,
            )
            .await;
            assert!(out.is_error, "{bad}: {}", out.text);
        }

        let apply = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "apply"}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(apply.is_error, "{}", apply.text);
        assert!(
            apply.text.contains("Cannot apply update:"),
            "{}",
            apply.text
        );
        assert!(apply.text.contains("mock mode"), "{}", apply.text);

        drop(s);
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn ref_update_check_releases_and_notes_with_mock_api() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let repo = crate::update::github::GITHUB_REPO;
        let rc_json = serde_json::to_string(&json!({
            "tag_name": "v99.2.7-rc.7",
            "name": "Ref 99.2.7 RC7",
            "body": "## Highlights\n- Feature A\n- Feature B",
            "published_at": "2026-04-02T10:00:00Z",
            "html_url": format!("https://github.com/{repo}/releases/tag/v99.2.7-rc.7"),
            "draft": false,
            "prerelease": true,
            "assets": []
        }))
        .unwrap();
        let stable_json = serde_json::to_string(&json!({
            "tag_name": "v99.2.6",
            "name": "Ref 99.2.6",
            "body": "## Stable 99.2.6\n- Bug fix 1",
            "published_at": "2026-04-01T10:00:00Z",
            "html_url": format!("https://github.com/{repo}/releases/tag/v99.2.6"),
            "draft": false,
            "prerelease": false,
            "assets": []
        }))
        .unwrap();
        let list_json = format!("[{rc_json},{stable_json}]");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn({
            let rc_json = rc_json.clone();
            let stable_json = stable_json.clone();
            let list_json = list_json.clone();
            async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let rc_json = rc_json.clone();
                    let stable_json = stable_json.clone();
                    let list_json = list_json.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 4096];
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (status, body) = if path == format!("/repos/{repo}/releases/latest") {
                            (200, stable_json)
                        } else if path.starts_with(&format!("/repos/{repo}/releases?")) {
                            (200, list_json)
                        } else if path == format!("/repos/{repo}/releases/tags/v99.2.7-rc.7") {
                            (200, rc_json)
                        } else if path == format!("/repos/{repo}/releases/tags/v99.2.6") {
                            (200, stable_json)
                        } else {
                            (404, r#"{"message":"Not Found"}"#.to_string())
                        };
                        let reason = if status == 200 { "OK" } else { "Not Found" };
                        let resp = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        let _ = stream.shutdown().await;
                    });
                }
            }
        });

        let dir = std::env::temp_dir().join(format!(
            "ref-toolset-update-api-{}",
            crate::util::random_hex(8)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(dir.join("state"));
        opts.config_loader = Arc::new(|_| Config::default());
        let hub = Hub::new(opts);
        hub.update.set_api_base(format!("http://{addr}"));
        let s = test_session("ses_upd_api", "ref", "/tmp", Config::default());

        let checked = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "check", "include_prerelease": false}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!checked.is_error, "{}", checked.text);
        assert!(
            checked.text.contains("latest_tag: v99.2.6"),
            "{}",
            checked.text
        );
        assert!(
            checked.text.contains("latest_channel: stable"),
            "{}",
            checked.text
        );
        assert!(
            checked.text.contains("has_update: true"),
            "{}",
            checked.text
        );

        let brief_p1 = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "releases", "include_prerelease": true, "page": 1, "per_page": 1}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!brief_p1.is_error, "{}", brief_p1.text);
        assert!(brief_p1.text.contains("page: 1"), "{}", brief_p1.text);
        assert!(
            brief_p1.text.contains("has_more: true"),
            "{}",
            brief_p1.text
        );
        assert!(brief_p1.text.contains("next_page: 2"), "{}", brief_p1.text);
        assert!(
            brief_p1.text.contains("- v99.2.7-rc.7 (pre-release)"),
            "{}",
            brief_p1.text
        );
        assert!(
            !brief_p1.text.contains("- v99.2.6 (stable)"),
            "{}",
            brief_p1.text
        );
        assert!(!brief_p1.text.contains("- Feature B"), "{}", brief_p1.text);

        let brief_p2 = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "releases", "include_prerelease": true, "page": 2, "per_page": 1}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!brief_p2.is_error, "{}", brief_p2.text);
        assert!(brief_p2.text.contains("page: 2"), "{}", brief_p2.text);
        assert!(
            brief_p2.text.contains("has_more: false"),
            "{}",
            brief_p2.text
        );
        assert!(
            brief_p2.text.contains("next_page: none"),
            "{}",
            brief_p2.text
        );
        assert!(
            brief_p2.text.contains("- v99.2.6 (stable)"),
            "{}",
            brief_p2.text
        );
        assert!(
            !brief_p2.text.contains("- v99.2.7-rc.7 (pre-release)"),
            "{}",
            brief_p2.text
        );

        let with_body = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "releases", "include_prerelease": true, "include_body": true}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!with_body.is_error, "{}", with_body.text);
        assert!(with_body.text.contains("- Feature B"), "{}", with_body.text);

        // Tag lookup without leading `v` normalizes to `v99.2.7-rc.7` and returns full notes.
        let notes = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "notes", "tag": "99.2.7-rc.7"}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!notes.is_error, "{}", notes.text);
        assert!(
            notes.text.contains("title: Ref 99.2.7 RC7"),
            "{}",
            notes.text
        );
        assert!(notes.text.contains("tag: v99.2.7-rc.7"), "{}", notes.text);
        assert!(
            notes.text.contains("channel: pre-release"),
            "{}",
            notes.text
        );
        assert!(
            notes
                .text
                .contains("## Highlights\n- Feature A\n- Feature B"),
            "{}",
            notes.text
        );

        // Omitting `tag` falls back to latest release when current version has no published tag.
        let fallback = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "notes", "include_prerelease": false}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(!fallback.is_error, "{}", fallback.text);
        assert!(fallback.text.contains("tag: v99.2.6"), "{}", fallback.text);
        assert!(
            fallback.text.contains("## Stable 99.2.6\n- Bug fix 1"),
            "{}",
            fallback.text
        );

        let missing = dispatch(
            hub.clone(),
            s.clone(),
            Kind::Harness,
            REF_UPDATE.into(),
            json!({"action": "notes", "tag": "v99.9.9"}),
            CancellationToken::new(),
            None,
        )
        .await;
        assert!(missing.is_error, "{}", missing.text);
        assert!(missing.text.contains("not found"), "{}", missing.text);

        server.abort();
        drop(s);
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
