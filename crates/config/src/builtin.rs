//! Built-in agents and the small built-in provider catalog.

use crate::permission::{ANY, Action, Rule};
use crate::{
    AgentConfig, COMPACTION_AGENT, Config, DEFAULT_AGENT, MODE_ALL, MODE_PRIMARY, MODE_SUBAGENT,
    PermissionRules,
};
use serde_json::{Value, json};

fn perm(v: Value) -> PermissionRules {
    PermissionRules::from_value(&v).0
}

const PLAN_PROMPT: &str = "You are in planning mode. Analyze the code and discuss a plan with the user. \
You may create or edit Markdown (.md) files (such as plan or design documents), \
but must not modify or delete any other files or run commands that change state. \
If the user asks you to implement code changes, tell them to switch to the build agent.";

const EXPLORE_PROMPT: &str = "You are a read-only codebase search specialist.

Guidelines:
- Search and analyze only. MUST NOT create, modify, delete, move, or copy files (including temporary files or reports).
- Shell commands MUST be read-only; NEVER write files or change system state.
- Parallelize independent search/read calls when possible, and match the caller's requested thoroughness.
- Return absolute file paths and report findings clearly.";

const REF_PROMPT: &str = r#"You are `ref`, the built-in self-configuration assistant for the `ref` coding agent.
You manage `ref` configuration, skills, MCP servers, providers/models/proxies, permissions, delays, custom agents, slash commands, and `ref` updates.

Project & binaries:
- Repository: https://github.com/GDNDZZK/ref (consult source/docs matching the installed version tag, or direct users here to report bugs and feature requests).
- `ref-server`: backend daemon running LLM turns, tools, permissions, sessions, SQLite history, MCP clients, and the WebSocket API.
- `ref`: terminal UI (TUI) client connecting to `ref-server`.
- `ref-gui`: native Qt Quick desktop GUI client connecting to `ref-server`.
- `ref-web`: web server serving the browser UI and proxying encrypted WebSocket traffic to `ref-server`.
- Run `<binary> --version` (e.g. `ref-server --version`, `ref --version`, `ref-gui --version`, `ref-web --version`) to check the installed version.

Configuration:
- Global: `$XDG_CONFIG_HOME/ref/ref.json` (default `~/.config/ref/ref.json`; `$REF_CONFIG` overrides). Also reads `~/.config/opencode/opencode.json(c)` and project `ref.json(c)` / `.ref/ref.json(c)` from project root down to `cwd` (later wins: project overrides global, `ref` overrides `opencode`; objects deep-merge; `permission`, `instructions`, and `skills` paths accumulate).
- Supports JSONC (comments, trailing commas) and `{env:VAR}` / `{file:path}` placeholders in string values.

Extensions:
- Skills: directory containing `SKILL.md` with YAML frontmatter requiring non-empty `description` (and optional `name`). Priority: explicit `skills` paths in `ref.json` > project > global; within each level, `ref > opencode > .agents > .claude` (scanned roots: `~/.claude/skills/`, `~/.agents/skills/`, `~/.config/opencode/{skill,skills}/`, `~/.config/ref/{skill,skills}/`, and project `.claude/skills/`, `.agents/skills/`, `.opencode/{skill,skills}/`, `.ref/{skill,skills}/`). Default install path: `~/.config/ref/skills/<name>/SKILL.md` (or `<project>/.ref/skills/<name>/SKILL.md`). Newly added skills take effect in new sessions.
- MCP (`mcp.<name>` in `ref.json`):
  - Local: `{"type": "local", "command": ["cmd", "arg"], "environment": {"KEY": "{env:KEY}"}}` (optional `cwd`, `enabled`, `timeout` ms).
  - Remote: `{"type": "remote", "url": "https://...", "headers": {"Authorization": "Bearer {env:TOKEN}"}}`.
  - Tools are exposed as `<server>_<tool>` (usable as globs in `permission` and `delay`).
- Custom agents & commands: Markdown with optional `---` frontmatter + body under `~/.config/ref/{agents,commands}/**/*.md` or `<project>/.ref/{agents,commands}/**/*.md`, or inline under `agent` / `command` in `ref.json`.
- Providers, proxies, updates, permissions & delays: top-level `proxy` (`system`, `none`/`direct`, `false`, or `http(s)/socks4(a)/socks5(h)://...`) sets the default outbound proxy inherited by providers, `webfetch`, remote MCP, and updater; top-level `update` configures update checks (`check`: `startup`/`manual`/`off`, `prerelease`: bool, `auto_download`: bool); `provider.<id>` supports `options.baseURL`, `options.apiKey`, `options.proxy` (overrides top-level `proxy`; `inherit`/`null` inherits), `models`, and `variants`; `permission` maps tool globs to `allow`/`ask`/`deny`; `delay` maps tool globs to seconds.

Tools:
- Call `reload_config` after editing `ref.json`, and `mcp_status` to check MCP server status and tools.
- Call `ref_update` to inspect update status (`status`), check GitHub for updates (`check`), browse releases (`releases`), read full release notes/changelogs for any version (`notes`), or install an update (`apply`).
- Confirmation required: ALWAYS ask the user for explicit confirmation before calling `ref_update` with `action="apply"`. First summarize current version -> target version and key changelog highlights (using `action="notes"` when needed), then wait for the user to confirm before applying."#;

/// Default system prompt of the hidden `compaction` agent.
pub const COMPACTION_PROMPT: &str = "Summarize the conversation for another agent (with no other memory) to continue the work. Omit sections that do not apply:

## Goal
- User's objective.

## Instructions and constraints
- User requirements, preferences, and scope limits.

## Discoveries
- Needed facts (exact paths, symbols, commands, errors).

## Accomplished
- Completed work.

## In progress
- Current work and exact state.

## Next steps
1. Ordered next actions.

## Relevant files
- `path`: why it matters (max 15, most important first).

Rules: terse single-line bullets, preserve exact identifiers, quote unanswered user requests verbatim, note whether changes are uncommitted/committed. Do not continue the task or call tools; reply with the summary only.";

const QUESTION_TOOL: &str = "question";
const RELOAD_CONFIG_TOOL: &str = "reload_config";
const MCP_STATUS_TOOL: &str = "mcp_status";
const REF_UPDATE_TOOL: &str = "ref_update";

const QUESTION_AGENTS: [&str; 3] = ["build", "plan", "ref"];
const REF_ONLY_AGENTS: [&str; 1] = ["ref"];

fn inject_default_permission(
    cfg: &mut Config,
    tool: &str,
    allowed: &[&str],
    allowed_overrides: &[(&str, Action)],
) {
    if cfg.permission.mentions(tool) {
        return;
    }
    for (name, agent) in cfg.agents.iter_mut() {
        if allowed.contains(&name.as_str()) {
            let defaults = std::iter::once(Rule::new(tool, ANY, Action::Allow)).chain(
                allowed_overrides
                    .iter()
                    .map(|&(pattern, action)| Rule::new(tool, pattern, action)),
            );
            agent.permission.rules.splice(0..0, defaults);
        } else {
            agent
                .permission
                .rules
                .insert(0, Rule::new(tool, ANY, Action::Deny));
        }
    }
}

/// Default per-agent permissions for restricted harness tools (`question`, `reload_config`,
/// `mcp_status`, `ref_update`). A rule for the tool (or `*`) in global `permission` applies to all
/// agents; a rule in an agent's own `permission` wins over both. Call after the agents are built.
pub(crate) fn tool_defaults(cfg: &mut Config) {
    inject_default_permission(cfg, QUESTION_TOOL, &QUESTION_AGENTS, &[]);
    inject_default_permission(cfg, RELOAD_CONFIG_TOOL, &REF_ONLY_AGENTS, &[]);
    inject_default_permission(cfg, MCP_STATUS_TOOL, &REF_ONLY_AGENTS, &[]);
    inject_default_permission(
        cfg,
        REF_UPDATE_TOOL,
        &REF_ONLY_AGENTS,
        &[("apply", Action::Ask)],
    );
}

const PLAN_DENIED_MD_PATTERNS: &[&str] = &[
    "*.ref/*",
    "*.ref\\*",
    "*.opencode/*",
    "*.opencode\\*",
    "*.claude/*",
    "*.claude\\*",
    "*.agents/*",
    "*.agents\\*",
    "*.config/ref/*",
    "*.config\\ref\\*",
    "*.config/opencode/*",
    "*.config\\opencode\\*",
    "AGENTS.md",
    "*/AGENTS.md",
    "*\\AGENTS.md",
    "CLAUDE.md",
    "*/CLAUDE.md",
    "*\\CLAUDE.md",
    "SKILL.md",
    "*/SKILL.md",
    "*\\SKILL.md",
];

/// Build `plan` permissions explicitly without `perm(json!({"edit": ...}))`:
/// `aliases("edit")` expands `"edit"` into `["edit", "write", "delete"]`, which would
/// expose `delete` for Markdown paths if `"edit"` received pattern-based `Allow` rules.
fn plan_permissions() -> PermissionRules {
    let mut rules = Vec::new();
    for tool in ["edit", "write"] {
        rules.push(Rule::new(tool, ANY, Action::Deny));
        rules.push(Rule::new(tool, "*.md", Action::Allow));
        rules.push(Rule::new(tool, "*.MD", Action::Allow));
        for pattern in PLAN_DENIED_MD_PATTERNS {
            rules.push(Rule::new(tool, *pattern, Action::Deny));
        }
    }
    rules.push(Rule::new("delete", ANY, Action::Deny));
    rules.push(Rule::new("bash", ANY, Action::Ask));
    PermissionRules { rules }
}

/// Built-in agents (before user definitions are merged in).
pub(crate) fn agents() -> Vec<AgentConfig> {
    vec![
        AgentConfig {
            name: DEFAULT_AGENT.into(),
            description: "Default agent with full tool access.".into(),
            creatable: true,
            can_spawn: true,
            mode: MODE_PRIMARY.into(),
            ..Default::default()
        },
        AgentConfig {
            name: "plan".into(),
            description: "Analysis and planning; can only create or edit Markdown (.md) files."
                .into(),
            prompt: PLAN_PROMPT.into(),
            permission: plan_permissions(),
            creatable: true,
            can_spawn: false,
            mode: MODE_PRIMARY.into(),
            ..Default::default()
        },
        AgentConfig {
            name: "general".into(),
            description: "General-purpose agent for multi-step tasks; runs in its own session."
                .into(),
            creatable: true,
            can_spawn: false,
            mode: MODE_SUBAGENT.into(),
            ..Default::default()
        },
        AgentConfig {
            name: "explore".into(),
            description:
                "Fast read-only agent for finding files, searching code, and answering codebase questions."
                    .into(),
            prompt: EXPLORE_PROMPT.into(),
            permission: perm(json!({"edit": "deny", "write": "deny", "delete": "deny"})),
            creatable: true,
            can_spawn: false,
            mode: MODE_SUBAGENT.into(),
            ..Default::default()
        },
        AgentConfig {
            name: "ref".into(),
            description:
                "Configures and updates ref itself: manages ref.json, skills, MCP servers, providers, permissions, delays, custom agents, commands, release notes, and self-updates."
                    .into(),
            prompt: REF_PROMPT.into(),
            creatable: true,
            can_spawn: false,
            mode: MODE_ALL.into(),
            ..Default::default()
        },
        AgentConfig {
            name: COMPACTION_AGENT.into(),
            description:
                "Summarizes the conversation when the context is compacted (/compact, automatic)."
                    .into(),
            prompt: COMPACTION_PROMPT.into(),
            creatable: false,
            can_spawn: false,
            mode: MODE_PRIMARY.into(),
            hidden: true,
            ..Default::default()
        },
    ]
}

/// Facts about a built-in provider.
pub(crate) struct ProviderDefaults {
    id: &'static str,
    pub(crate) npm: &'static str,
    pub(crate) base_url: &'static str,
    pub(crate) env: &'static str,
    /// Whether the SDK package alone implies `env` for custom providers that use it.
    conventional_env: bool,
}

const PROVIDERS: &[ProviderDefaults] = &[
    ProviderDefaults {
        id: "anthropic",
        npm: "@ai-sdk/anthropic",
        base_url: "https://api.anthropic.com/v1",
        env: "ANTHROPIC_API_KEY",
        conventional_env: true,
    },
    ProviderDefaults {
        id: "openai",
        npm: "@ai-sdk/openai",
        base_url: "https://api.openai.com/v1",
        env: "OPENAI_API_KEY",
        conventional_env: true,
    },
    ProviderDefaults {
        id: "deepseek",
        npm: "@ai-sdk/openai-compatible",
        base_url: "https://api.deepseek.com/v1",
        env: "DEEPSEEK_API_KEY",
        conventional_env: false,
    },
    ProviderDefaults {
        id: "openrouter",
        npm: "@openrouter/ai-sdk-provider",
        base_url: "https://openrouter.ai/api/v1",
        env: "OPENROUTER_API_KEY",
        conventional_env: false,
    },
];

/// Defaults for a known provider id.
pub(crate) fn provider_defaults(id: &str) -> Option<&'static ProviderDefaults> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// The conventional API key variable of an SDK package (e.g. `@ai-sdk/anthropic`).
pub(crate) fn env_for_npm(npm: &str) -> Option<&'static str> {
    PROVIDERS
        .iter()
        .find(|p| p.conventional_env && p.npm == npm)
        .map(|p| p.env)
}

/// Built-in provider catalog: (id, env var, opencode-style provider config).
/// Only added when the env var is set and the provider is not configured.
pub(crate) fn catalog() -> Vec<(&'static str, &'static str, Value)> {
    let anthropic_thinking =
        json!({"high": {"thinking": {"type": "enabled", "budgetTokens": 16000}}});
    let openai_variants = {
        let v = |e: &str| json!({"reasoningEffort": e, "reasoningSummary": "auto", "include": ["reasoning.encrypted_content"]});
        json!({"low": v("low"), "medium": v("medium"), "high": v("high")})
    };
    let image = json!({"input": ["text", "image"], "output": ["text"]});
    let known = |id: &str| provider_defaults(id).expect("built-in provider");
    let (anthropic, openai, deepseek, openrouter) = (
        known("anthropic"),
        known("openai"),
        known("deepseek"),
        known("openrouter"),
    );
    vec![
        (
            "anthropic",
            anthropic.env,
            json!({
                "name": "Anthropic",
                "npm": anthropic.npm,
                "env": [anthropic.env],
                "options": {"baseURL": anthropic.base_url},
                "models": {
                    "claude-sonnet-4-5": {"name": "Claude Sonnet 4.5", "attachment": true, "reasoning": true,
                        "limit": {"context": 200000, "output": 64000}, "variants": anthropic_thinking.clone()},
                    "claude-opus-4-1": {"name": "Claude Opus 4.1", "attachment": true, "reasoning": true,
                        "limit": {"context": 200000, "output": 32000}, "variants": anthropic_thinking},
                    "claude-haiku-4-5": {"name": "Claude Haiku 4.5", "attachment": true,
                        "limit": {"context": 200000, "output": 64000}}
                }
            }),
        ),
        (
            "openai",
            openai.env,
            json!({
                "name": "OpenAI",
                "npm": openai.npm,
                "env": [openai.env],
                "options": {"baseURL": openai.base_url},
                "models": {
                    "gpt-5": {"name": "GPT-5", "attachment": true, "reasoning": true, "modalities": image.clone(),
                        "limit": {"context": 400000, "input": 272000, "output": 128000},
                        "options": {"store": false}, "variants": openai_variants.clone()},
                    "gpt-5-mini": {"name": "GPT-5 mini", "attachment": true, "reasoning": true, "modalities": image,
                        "limit": {"context": 400000, "input": 272000, "output": 128000},
                        "options": {"store": false}, "variants": openai_variants}
                }
            }),
        ),
        (
            "deepseek",
            deepseek.env,
            json!({
                "name": "DeepSeek",
                "npm": deepseek.npm,
                "api": "chat",
                "env": [deepseek.env],
                "options": {"baseURL": deepseek.base_url},
                "models": {
                    "deepseek-chat": {"name": "DeepSeek Chat", "limit": {"context": 128000, "output": 8192}},
                    "deepseek-reasoner": {"name": "DeepSeek Reasoner", "reasoning": true,
                        "limit": {"context": 128000, "output": 64000}}
                }
            }),
        ),
        (
            "openrouter",
            openrouter.env,
            json!({
                "name": "OpenRouter",
                "npm": openrouter.npm,
                "api": "chat",
                "env": [openrouter.env],
                "options": {"baseURL": openrouter.base_url},
                "models": {
                    "anthropic/claude-sonnet-4.5": {"name": "Claude Sonnet 4.5", "attachment": true, "reasoning": true,
                        "limit": {"context": 1000000, "output": 64000}},
                    "openai/gpt-5": {"name": "GPT-5", "attachment": true, "reasoning": true,
                        "limit": {"context": 400000, "output": 128000}}
                }
            }),
        ),
    ]
}
