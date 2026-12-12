//! Tool list sent to the model (fixed order, `purpose` injected into every schema) and
//! dispatch of a single tool call to builtin / harness / peer / MCP implementations.

use crate::hub::Hub;
use crate::mcp::McpServer;
use crate::session::Session;
use ref_config::Config;
use ref_llm::ToolDef;
use ref_proto::{Todo, TodoStatus};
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
    fn ref_agent_gets_reload_config_and_mcp_status_only_by_default() {
        let dir =
            std::env::temp_dir().join(format!("ref-toolset-cfg-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = ref_config::load_in(None, &[], Some(&dir), &dir, &|_| None);
        let names = |agent: &str| -> Vec<String> {
            assemble(&cfg, agent, &[])
                .into_iter()
                .map(|e| e.def.name)
                .collect()
        };
        let ref_tools = names("ref");
        assert!(ref_tools.contains(&RELOAD_CONFIG.to_string()));
        assert!(ref_tools.contains(&MCP_STATUS.to_string()));
        for other in ["build", "plan", "explore"] {
            let tools = names(other);
            assert!(!tools.contains(&RELOAD_CONFIG.to_string()), "{other}");
            assert!(!tools.contains(&MCP_STATUS.to_string()), "{other}");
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
}
