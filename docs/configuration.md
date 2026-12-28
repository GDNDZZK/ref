**English** · [简体中文](configuration.zh-CN.md)

# Configuration

ref reads [opencode](https://opencode.ai)'s configuration format: providers, models, agents, permissions, MCP servers, and commands from an existing `opencode.json` are loaded. ref adds a few keys of its own (marked **ref** below).

Some opencode keys are accepted but have no effect: `command.<name>.agent` and `command.<name>.model`, the agent keys `steps` and `maxSteps`, and a model's `limit.input`. The agent key `mode` is used for one thing only (see [Agents](#agents)).

- [Quick start](#quick-start)
- [Where configuration is read from](#where-configuration-is-read-from)
- [Graphical editor and profiles](#graphical-editor-and-profiles)
- [Syntax](#syntax)
- [Top-level keys](#top-level-keys)
- [Providers and models](#providers-and-models)
- [Agents](#agents)
- [Permissions](#permissions)
- [Tool delays](#tool-delays)
- [Context compaction](#context-compaction)
- [Retries, images and TUI defaults](#retries-images-and-tui-defaults)
- [MCP servers](#mcp-servers)
- [Custom commands](#custom-commands)
- [Instructions, context files and skills](#instructions-context-files-and-skills)
- [Full example](#full-example)

## Quick start

Setting an API key is enough to get started. When one of these environment variables is set and you have not configured the provider yourself, ref adds the provider with a small built-in model list:

| Variable | Provider id | Built-in models |
|---|---|---|
| `ANTHROPIC_API_KEY` | `anthropic` | `claude-sonnet-4-5`, `claude-opus-4-1`, `claude-haiku-4-5` |
| `OPENAI_API_KEY` | `openai` | `gpt-5`, `gpt-5-mini` |
| `DEEPSEEK_API_KEY` | `deepseek` | `deepseek-chat`, `deepseek-reasoner` |
| `OPENROUTER_API_KEY` | `openrouter` | `anthropic/claude-sonnet-4.5`, `openai/gpt-5` |

For any other OpenAI-compatible endpoint, create `~/.config/ref/ref.json`:

```jsonc
{
  "model": "mymodels/some-model",
  "provider": {
    "mymodels": {
      "options": { "baseURL": "https://example.com/v1", "apiKey": "{env:MY_KEY}" },
      "models": {
        "some-model": { "limit": { "context": 200000, "output": 32000 } }
      }
    }
  }
}
```

## Where configuration is read from

All files that exist are loaded and merged. Later files win.

1. **Global directories**, in this order:
   - `~/.config/opencode/` (or `$OPENCODE_CONFIG_DIR` when set)
   - `~/.config/ref/`

   In each directory, load `opencode.json`, `opencode.jsonc`, `config.json`, then the `active` file from `profiles.json` or, if unset, both `ref.json` and `ref.jsonc` in that order. `$XDG_CONFIG_HOME` replaces `~/.config` when set.
2. **Explicit files**: `$OPENCODE_CONFIG`, then `$REF_CONFIG`. A path that does not exist produces a warning.
3. **Project directories**, from the git root (the nearest ancestor containing `.git`) down to the working directory. Outside a git repository, only the working directory is used. In each directory:
   `opencode.json`, `opencode.jsonc`, `.opencode/opencode.json`, `.opencode/opencode.jsonc`, `ref.json`, `ref.jsonc`, `.ref/ref.json`, `.ref/ref.jsonc`.

Markdown agents and commands are loaded from the same global directories and from every `.opencode/` and `.ref/` directory (see [Agents](#markdown-agents) and [Custom commands](#markdown-commands)).

**How files are merged:** objects are merged key by key, recursively. Any other value (string, number, array) replaces the earlier one. Three things are collected from every file instead of replaced: permission rules (appended in order), `instructions`, and skill paths.

Configuration is read again for every new session, on `/cd`, and on `/reload` (`/reload-config`, or *Reload* for the active profile). A successful reload updates live sessions in place (falling back if an agent, model, or variant was removed, refreshing context limits, and rebuilding system prompts on the next step without interrupting a running turn), reconciles MCP servers (retrying failed servers and closing removed, disabled, or changed ones), and broadcasts the update to connected clients.

Ordinary configuration errors such as invalid JSON, unknown permission actions or a missing `template` can cause a file or entry to be skipped with a warning in the client and [backend log](cli.md#files-and-directories). A missing or inconsistent [subscription](#remote-subscriptions) baseline can block editing or loading instead.

## Graphical editor and profiles

Open the global profile editor in `ref-gui` or `ref-web` with `/config` (`/configuration`), Command Palette → *Configuration*, the sidebar footer button, or *Settings* → *Edit ref.json…*. Selecting a profile to view or edit does not activate it. Use *Set active* to change the selection in `profiles.json`. Press `ctrl+s` (`cmd+s` on macOS) to save. Closing or switching profiles with unsaved changes prompts for confirmation.

- **Visual and JSON modes.** *Visual* mode groups every configuration key into six sections (*General*, *Providers & Models*, *Agents*, *Permissions & Delays*, *MCP Servers*, *Commands & Skills*), with provider presets, model and variant editors, built-in agent overrides, ordered permission rule tables, and tool-delay tables; *JSON* mode edits the raw JSONC text directly. Edits patch the unexpanded JSON object in place: untouched keys, `extraBody`, and `{env:VAR}` / `{file:...}` placeholders remain intact. Secret fields mask literal API keys (`•••`) with a show/hide toggle while keeping `{env:VAR}` and `{file:...}` placeholders visible alongside live `{VAR} set` / `{VAR} unset` badges (expanded secret values are never sent to the UI).
- **JSON preview.** A single-line file may be indented for display only. Copying the preview or choosing *Edit original* does not reformat the file.
- **Profiles.** The switcher uses `~/.config/ref/profiles.json` and recognizes legacy `ref.json.<n>.bak` files. Relative paths start at `~/.config/ref/` (or `$XDG_CONFIG_HOME/ref/`); `~/` starts at your home directory. Removing an external profile removes the reference, not the file. Editing it writes to the actual file. Set `"$name"` at the top level of a profile to give it a readable label.
- **Overrides.** The editor can warn about later files overriding the active profile. You are editing one unexpanded file, not the merged configuration of a session. Resetting a key does not remove values from other layers.

### Remote subscriptions

Use *+ New* → *From URL* to keep your existing file, or *Subscribe* to bind an existing profile. **Binding a new URL replaces the target file on success.** Back it up first. Only subscribe to sources you trust with settings such as provider endpoints, permissions and MCP commands. Use HTTPS: HTTP also works, but exposes the URL and configuration to interception and tampering. The backend accepts a UTF-8 JSON/JSONC object up to 2 MiB and does not follow cross-origin redirects.

The manifest below shows a subscription alongside an unrelated active profile. The editor rewrites the manifest as standard JSON without comments. Adding a row by hand does not establish the required subscription baseline.

```jsonc
// ~/.config/ref/profiles.json (hand-edited JSONC; UI writes standard JSON)
{
  "active": "work.json",
  "files": [
    "ref.json",
    "work.json",
    "~/dotfiles/ref/shared.jsonc"
  ],
  "subscriptions": [
    {
      "name": "Team config",
      "file": "team.json",
      "url": "https://example.com/ref.json",
      "auto_update": true,
      "interval_minutes": 60,      // default 60, minimum 5
      "update_on_startup": true,   // defaults to auto_update
    },
  ],
}
```

**Save keeps the subscription.** The file on disk combines the last accepted download with your saved structural changes. Unmodified fields follow the source. Additions and replacements stay local; deleting a source field keeps it absent from this file even if the source brings it back. A deletion is not a JSON `null`. Arrays and ordered rule blocks such as `permission` and `delay` are edited as units. Local comments and formatting are not saved as subscription changes.

**Reset changes the draft only.** It uses the latest candidate already held by the backend, or the accepted download if there is no candidate. Preview does not fetch, write files or reload sessions.

1. Reset a modified item to follow the source again, keeping unrelated edits. If the source omits a key, reset removes it so inheritance or defaults can apply; it does not write the displayed default. Reset the whole field when requested. *Reset all* asks before replacing the entire draft, including unsaved edits.
2. Review the draft. You can undo or redo a reset, make another edit, or discard the draft. **Save even if the text looks unchanged.** For example, if you changed `retry.max_delay` from `60` to `90` and the source later also says `90`, your override still pins `90` until you reset and save.
3. Save checks the file revision and recomputes the changes from the final draft. Editing a reset field again before saving can create a new override. To stop following the source altogether, use *Unlink*: this keeps the current file, not a pending download.

**Refresh and reload are different.** Saving, activating a profile and background updates do not reload all live sessions. New sessions or later prompts may already use saved changes.

- `auto_update` schedules background checks, even for inactive profiles. `update_on_startup` controls startup checks independently; a check within the last minute suppresses another startup check.
- *Reload* on an inactive subscription fetches that file without reloading live sessions; on an inactive local profile it rereads disk. `/reload` or *Reload* on the active profile tries to refresh the active subscription first, then reloads sessions and MCP servers. A fetch failure leaves the previous file in place and produces a warning. The `reload_config` tool reads disk without fetching.

**If an update or save fails:**

- A conflicting download can be held as a candidate without replacing the working file. Use *Reset conflicting items* together or *Reset all*, review and save. A change requiring trust review cannot be approved by resetting. Verify the destination and execution settings independently. To change URLs with saved edits or a pending candidate, create a separate subscription or back up and explicitly unlink first.
- If the revision is stale or a save was not confirmed, copy your draft somewhere private and reopen the profile to check what was committed before retrying. Reapply edits and resets as needed; copying text alone does not preserve pending resets.

**Upgrade and recovery.** Stop old backends and back up the config directory and external profiles together. Upgrade `ref-server`, `ref`, `ref-gui` and `ref-web` together to protocol 8 and refresh open Web pages. Protocol 7 clients cannot edit through the new server; cross-version control is limited to `--status` and `--stop`. Do not share the same files with an old backend: it can detach a subscription on save.

`subscriptions-state.json` contains more than check times and errors: it can hold the downloaded configuration, local changes and pending candidates. Keep the manifest, files, state, transaction journal and backups private; they can contain tokens or secrets. Do not publish them, edit managed files outside the editor, or remove lock or recovery files.

An eligible rc.11 entry migrates with no local overrides when the valid file matches its recorded SHA-256. The first refresh after migration fetches without the old cache validators. Previously unlinked files stay local. Do not downgrade with migrated subscriptions still bound; preserve a pre-upgrade backup.

Missing digests, external edits (even formatting), unsafe permissions or damaged state can block migration or editing. Preserve the current files, check permissions and restore the configuration and state together from a trusted, consistent backup. A separate trusted subscription is an option only if the backend can still load the active configuration for proxy settings and validate and update the subscription state table. A modified active file or a corrupt table can block creation too. Do not invent a baseline or delete state to force a refresh.

## Syntax

- **JSONC**: `//` and `/* */` comments and trailing commas are allowed in every file.
- **`{env:VAR}`** in any string is replaced with the variable's value, or with an empty string when it is unset.
- **`{file:path}`** is replaced with the file's contents, trimmed. `~` and relative paths are resolved against the directory of the config file that contains it. A file that cannot be read produces a warning and an empty string.

```jsonc
{
  "provider": {
    "work": {
      "options": {
        "apiKey": "{env:WORK_API_KEY}",
        "headers": { "X-Team": "{file:~/.config/ref/team-id}" },
      },
    },
  },
}
```

## Top-level keys

| Key | Type | Default | Meaning |
|---|---|---|---|
| `$name` | string | none | **ref** Optional profile label shown in the graphical configuration switcher. |
| `model` | `"provider/model"` or `"provider/model#variant"` | first configured model | Model (and optional default variant) for agents that do not set one (the desktop GUI and Web UI configuration panels provide a linked `model#variant` selector). |
| `small_model` | `"provider/model"` or `"provider/model#variant"` | session model (without inheriting its reasoning variant) | Used only to automatically generate session titles (the desktop GUI and Web UI configuration panels provide a linked variant selector). Titles are submitted via a dedicated `set_title` tool call (plain-text replies are ignored). |
| `default_agent` | string | `"build"` | Agent for new sessions. |
| `proxy` | string, `false`, or `null` | `"system"` | **ref** Global outbound proxy inherited by providers (unless overridden), `webfetch`, and remote MCP servers (loopback MCP endpoints always connect directly). Accepts `"system"`, `"none"` / `"direct"` / `false`, or an `http(s)` / `socks4(a)` / `socks5(h)` URL. |
| `provider` | object | built-ins from env vars | [Providers and models](#providers-and-models). |
| `enabled_providers` | string[] | all | Only these provider ids are loaded. |
| `disabled_providers` | string[] | none | These provider ids are skipped. |
| `agent` | object | built-in agents | [Agents](#agents). `mode` is accepted as an older name. |
| `permission` | string or object | everything allowed | [Permissions](#permissions). |
| `tools` | object | | Older opencode form: `{"bash": false}` denies a tool. |
| `delay` | object or number | no delay | **ref** [Tool delays](#tool-delays). |
| `compaction` | object | auto at 90% | **ref** [Context compaction](#context-compaction). |
| `retry` | object | `max_delay` 600, all hint toggles `true` | **ref** [Retries](#retries-images-and-tui-defaults). |
| `images` | object | `{"auto_resize": true}` | **ref** [Images](#retries-images-and-tui-defaults). |
| `tui` | object | | **ref** [TUI defaults](#retries-images-and-tui-defaults). |
| `update` | object | `{"check": "startup", "prerelease": false, "auto_download": false}` | **ref** Built-in update checker settings: `check` (`"startup"` \| `"manual"` \| `"off"`), `prerelease` (include prereleases), and `auto_download` (reserved for background download). |
| `mcp` | object | none | [MCP servers](#mcp-servers). |
| `command` | object | none | [Custom commands](#custom-commands). |
| `instructions` | string[] | none | Extra instruction files or globs. |
| `skills` | string[] or `{"paths": [...]}` | none | Extra skill directories. |

## Providers and models

```jsonc
"provider": {
  "<provider id>": {
    "name": "Display name",                  // default: the id
    "npm": "@ai-sdk/openai-compatible",      // selects the API, see below
    "api": "chat",                           // overrides npm: "chat" | "responses" | "anthropic"
    "env": ["MY_KEY", "MY_OTHER_KEY"],       // env vars to read the API key from
    "options": {
      "baseURL": "https://example.com/v1",
      "apiKey": "{env:MY_KEY}",
      "headers": { "X-Org": "acme" },
      "setCacheKey": true,
      "chunkTimeout": 300000,
      "proxy": "system"
    },
    "whitelist": ["model-a"],                // only these models
    "blacklist": ["model-b"],                // never these models
    "models": { /* see Model fields below */ }
  }
}
```

### API selection

ref speaks three APIs. It picks one from `npm`, unless `api` is set:

| `npm` | API |
|---|---|
| `@ai-sdk/anthropic`, `@ai-sdk/google-vertex/anthropic` | Anthropic Messages |
| `@ai-sdk/openai`, `@ai-sdk/azure` | OpenAI Responses |
| anything else, or missing | OpenAI Chat Completions |

`api` accepts `chat` (also `openai-chat`, `openai-compatible`, `completions`, `chat-completions`), `responses` (also `openai-responses`, `openai`) and `anthropic` (also `messages`, `anthropic-messages`). If `api` holds an `http(s)://` URL, as models.dev files do, it is used as the base URL instead.

### Provider fields

| Field | Meaning |
|---|---|
| `options.baseURL` | API base URL (`baseUrl` and `base_url` also work). The ids `anthropic`, `openai`, `deepseek` and `openrouter` have a default. |
| `options.apiKey` | API key (`api_key` also works). |
| `env` | When `apiKey` is empty, the first non-empty variable in this list is used. For the four built-in ids the conventional variable is the default, and `@ai-sdk/anthropic` / `@ai-sdk/openai` also fall back to `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`. |
| `options.headers` | Extra HTTP headers for every request. |
| `options.setCacheKey` | Send a per-session prompt cache key. Default: on for the Responses API and for `api.openai.com`. |
| `options.chunkTimeout` | Milliseconds to wait for the next streamed chunk before the request is retried. Default `300000`. |
| `options.proxy` | **ref** Per-provider proxy override. Default: inherit top-level `proxy` (when unset, `null`, `""`, or `"inherit"`). Set `"system"` to explicitly follow OS system proxy settings and `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY`; set `"none"`, `"direct"`, or `false` to connect directly; or provide a proxy URL supporting `http://`, `https://`, `socks5://`, `socks5h://`, `socks4://`, and `socks4a://` (with optional `user:pass@` credentials and `{env:VAR}` expansion). `socks5h://` and `socks4a://` resolve DNS through the proxy, whereas `socks5://` and `socks4://` resolve DNS locally; the proxy setting also applies to `localhost`, `127.0.0.1`, and `::1` without special bypass. |
| `whitelist` / `blacklist` | Filter the `models` map by key. |

### Model fields

```jsonc
"models": {
  "some-model": {
    "id": "vendor/some-model-2026",     // id sent to the API (default: the key)
    "name": "Some Model",               // display name (default: the key)
    "limit": {
      "context": 200000,                // context window in tokens (default 128000)
      "output": 32000,                  // max output tokens
      "input": 180000,                  // accepted for opencode compatibility, not used
      "compact": 120000,                // ref: recommended compaction point in tokens
      "threshold": 0.8                  // ref: automatic compaction point for this model (fraction, or tokens if above 1)
    },
    "attachment": true,                 // accepts images (or "modalities": {"input": ["text", "image"]})
    "reasoning": true,                  // reasoning model ("thinking" also works)
    "temperature": 0.7,                 // only numbers are sent; opencode's `true` is ignored
    "top_p": 0.9,
    "headers": { "X-Model": "1" },
    "options": { "reasoningEffort": "medium" },
    "variants": {
      "high": { "reasoningEffort": "high" },
      "off":  { "disabled": true }      // removed
    },
    "disabled": false                   // true removes the model
  }
}
```

A model is referred to as `provider/model`, and with a variant as `provider/model#variant` (for example `--model openai/gpt-5#high`). `ctrl+t` in the TUI cycles through a model's variants.

### Request options

`options` are added to the request body. Keys are written in camelCase as in opencode and converted to snake_case for the API, so `reasoningEffort` becomes `reasoning_effort`. Objects are merged in this order, later winning:

1. the model's `options`
2. the agent's `options`, plus any unrecognized keys on the agent itself
3. the selected variant

For example, `{"thinking": {"type": "enabled", "budgetTokens": 16000}}` enables extended thinking on the Anthropic API. On the Responses API, `{"reasoningEffort": "high", "reasoningSummary": "auto"}` sets `reasoning.effort` and `reasoning.summary`.

`extraBody` (or `body`) is merged into the request body as it is, without key conversion. Use it for fields that must keep their exact spelling.

### Which model a session uses

A new session uses its agent's `model` (with the agent's `variant`). If the agent does not specify one, it falls back to the top-level `model`, and otherwise to the first model of the first provider. `--model` on the command line and the model picker (`ctrl+x m` or `/models`) pin a model for one session: on `/reload`, unpinned sessions follow changes to the agent or top-level default, whereas pinned sessions keep their model unless it was removed from configuration.

## Agents

An agent is a system prompt plus settings: a default model, permissions and delays. Every session runs one agent. `tab` in the TUI cycles agents, and `ctrl+x a` opens the agent list.

### Built-in agents

| Agent | Purpose | Restrictions |
|---|---|---|
| `build` | Default agent with full tool access. | Can create and close other sessions (`can_spawn`). |
| `plan` | Analysis and planning (can only write/edit `.md` files). | `edit`/`write` allowed only for `*.md`/`*.MD` (excluding agent/config/instruction/skill files); `delete` denied; `bash` asks. |
| `general` | Multi-step tasks in a session of its own. | None. |
| `explore` | Fast, read-only codebase exploration. | `edit`, `write`, `delete` denied. |
| `ref` | Built-in self-configuration assistant for `ref.json`, skills, MCP servers, providers, permissions, delays, agents, and commands. | `mode: all`. Has `question`, `reload_config`, and `mcp_status` enabled by default. |
| `compaction` | Hidden. Writes the summary when a session is compacted. | Cannot run a session. |

You can change any built-in agent by defining an agent with the same name; only the fields you set change. `"disable": true` removes an agent. Setting `model` on `compaction` makes summaries use that model instead of the session's model.

### Agent fields

```jsonc
"agent": {
  "reviewer": {
    "description": "Reviews diffs and reports problems.",
    "display_description": "Code reviewer",
    "prompt": "{file:./prompts/reviewer.md}",
    "model": "anthropic/claude-sonnet-4-5",
    "variant": "high",
    "temperature": 0.2,
    "top_p": 0.9,
    "options": { "maxTokens": 8000 },
    "permission": { "edit": "deny", "bash": { "*": "ask", "git diff*": "allow" } },
    "delay": { "bash": 0 },
    "creatable": true,
    "can_spawn": false,
    "color": "#e5c07b",
    "hidden": false,
    "mode": "subagent"
  }
}
```

| Field | Default | Meaning |
|---|---|---|
| `description` | `""` | Given to agents that can create sessions, so they know when to use this one. Also shown in the agent list unless `display_description` is set. |
| `display_description` | | **ref** Shown in the TUI, GUI and Web UI instead of `description`. Models still get `description`. Empty or blank falls back to `description`. |
| `prompt` | `""` | Agent prompt, placed at the start of the system prompt. `{file:...}` is the usual way to keep it in a separate file. |
| `model`, `variant` | | Default model for sessions with this agent. |
| `temperature`, `top_p` | | Sampling parameters. |
| `options` | | Request options merged over the model's options (see [Request options](#request-options)). Unrecognized keys on the agent are treated as options too. |
| `permission` | | Rules evaluated after the global rules, so they take priority. |
| `delay` | | Delays evaluated before the global ones. |
| `creatable` | `true` | **ref** Other sessions may create sessions with this agent. |
| `can_spawn` | `false` (`true` for `build`) | **ref** The agent gets the `create_session`, `resume_session` and `close_session` tools. `spawn` also works. |
| `color` | | Color of the agent's name in the TUI. |
| `hidden` | `false` | Not listed in the TUI and not offered to other sessions. |
| `mode` | | opencode's `primary` / `subagent` / `all`. ref does not restrict agents by mode. It matters only when there is no `build` agent and no valid `default_agent`: the first agent that is not `subagent` and not hidden becomes the default. |
| `disable` | `false` | Remove the agent (`disabled` also works). |

`steps` and `maxSteps` are accepted and ignored.

### Markdown agents

An agent can also be a markdown file. The file name without `.md` is the agent name, the body is the prompt, and the frontmatter holds the other fields:

```markdown
---
description: Reviews diffs and reports problems.
model: anthropic/claude-sonnet-4-5
permission:
  edit: deny
  bash:
    "*": ask
    "git diff*": allow
---
You review code changes. Report bugs, risky changes and missing tests.
Do not modify files.
```

ref looks for these files in `agent/`, `agents/`, `mode/` and `modes/` (including subdirectories) under `~/.config/opencode/`, `~/.config/ref/` and every project `.opencode/` and `.ref/` directory. Files under `mode/` or `modes/` become `primary` agents. The frontmatter supports `key: value` pairs, quoted strings, numbers, booleans, `[a, b]` and `- item` lists, `|` and `>` block text and nested maps by indentation.

## Permissions

Each tool call is checked against the permission rules before it runs. The result is one of:

- `allow`: run it.
- `ask`: the UI prompts for confirmation. `ctrl+enter` (`cmd+enter` on macOS; `ctrl+y` also works in TUI) allows this call, `ctrl+shift+enter` (`cmd+shift+enter` on macOS; `ctrl+s` also works in TUI) allows every call of this tool for the rest of the session, and `esc` denies it.
- `deny`: refuse it. The model gets an error and continues.

`auto`, `yes` and `true` also mean allow; `confirm` and `prompt` mean ask; `reject`, `no` and `false` mean deny.

```jsonc
"permission": {
  "*": "allow",
  "bash": { "*": "ask", "git status*": "allow", "git diff*": "allow", "rm *": "deny" },
  "edit": { "*": "allow", "*.lock": "deny" },
  "webfetch": { "*": "ask", "https://docs.rs/*": "allow" },
  "mcp_github_*": "ask"
}
```

`"permission": "ask"` applies one action to every tool.

**What a pattern matches.** The key is a tool name and may be a glob (`*` and `?`), for example `mcp_*`. The pattern under a tool is matched against:

| Tool | Subject |
|---|---|
| `bash` | the command |
| `read`, `edit`, `write`, `delete`, `grep`, `find` | the `path` argument as the model wrote it (relative or absolute) |
| `webfetch` | the URL |
| other tools (MCP, cross-session) | nothing: only `"*"` applies |

A pattern ending in ` *` also matches the bare command: `"git *"` matches `git` as well as `git log`.

**Order.** Rules are checked in the order they are written, across all files, and the last matching rule wins. Agent rules are checked after global rules, so an agent's rule beats a global one. When no rule matches, the call is allowed.

**Markdown image previews.** When a successfully completed assistant reply becomes visible in the GUI or WebUI, even in history, `ref-server` can load its Markdown images automatically. Local files are on the **server**, relative to the current session directory unless absolute. `read` applies to the input path and the resolved target, **including files outside the working directory**. The default allow can therefore expose those images to ordinary frontends viewing the session. Read-only observers cannot request new previews.

For public HTTPS images, `webfetch` is checked at every hop, including redirects to other domains. Each contacted site can see the server's outbound IP, the time of access and its URL, including query parameters. Ordinary links do not trigger previews.

Only configured `allow` or the default allow permits a preview. `ask` and `deny` block it without prompting; a previous session-wide tool approval does not override them. For example, `"permission": { "read": "ask", "webfetch": "deny" }` blocks both kinds unless overridden by later or agent rules. These rules also affect the tools themselves.

**Tool aliases.** opencode's tool names are mapped to ref's: `edit` covers `edit`, `write` and `delete`; `write`, `patch`, `multiedit` and `apply_patch` cover `write` and `edit`; `glob`, `list` and `ls` mean `find`; `shell` means `bash`; `fetch` and `web_fetch` mean `webfetch`.

**The `question` tool.** Like in opencode, `question` is allowed for the built-in `build`, `plan`, and `ref` agents and denied for every other agent, custom agents included, so those do not get the tool. Any rule for `question` in the global `permission` (with or without a pattern) or a `"*"` rule overrides this per-agent default and applies to every agent, while a rule in an agent's own `permission` takes precedence over both. `"ask"` asks for permission first and then shows the question. For example, `"agent": {"general": {"permission": {"question": "allow"}}}` lets `general` ask. See [question](tools.md#question).

**`reload_config` and `mcp_status`.** By default, these two configuration tools are allowed only for the built-in `ref` agent and denied (so not offered) for all other built-in and custom agents. Like `question`, any matching rule in global `permission` (or `"*"`) overrides this default for all agents, and an agent's own `permission` rules take precedence over both.

**Disabled tools.** When a tool's last `"*"` rule is `deny` and no pattern rule allows or asks for it, the tool is not offered to the model at all. The older form `"tools": {"bash": false}` does the same.

## Tool delays

**ref** A delay makes ref wait before running a tool call, so you can read it first. The UI shows a countdown: *Run now* (`ctrl+enter`, `cmd+enter` on macOS, or `ctrl+y` in TUI) skips the remaining wait and runs the call immediately, while `esc` cancels it.

```jsonc
"delay": { "*": 0, "bash": 2, "delete": 5, "mcp_*": 1 }
```

Keys are tool-name globs and values are seconds. The last matching key wins. `"delay": 3` applies to every tool. An agent's `delay` is checked first: if any of its keys matches, the global setting is not used.

## Context compaction

**ref** When a conversation fills the model's context window, ref compacts it: the `compaction` agent writes a summary, and the next requests send the summary instead of the older messages. When the session has a non-empty todo list, compaction appends it to the summary with a note that items may be stale relative to the summary. The full history stays in the session and in the TUI, with a divider where compaction happened.

```jsonc
"compaction": {
  "auto": true,        // compact automatically at `threshold` (default true)
  "recommend": 0.6,    // point the model is told to compact at (default 0.6)
  "threshold": 0.9     // automatic compaction point (default 0.9)
}
```

Values up to 1 are fractions of the context window. Larger values are token counts. A model's `limit.compact` overrides `recommend` for that model. A model's `limit.threshold` overrides `threshold` for that model, with the same meaning of the value.

The model sees both points through the `context_window` tool and can compact on its own with `compact_context`. You can compact any time with `ctrl+x c` or `/compact`.

## Retries, images and TUI defaults

```jsonc
"retry":  {
  "max_delay": 600,            // seconds; cap for the retry backoff
  "respect_headers": true,     // honor Retry-After / x-ratelimit-reset-* headers
  "respect_body_fields": true, // honor structured JSON/SSE retry fields
  "parse_error_text": true     // extract durations from error message text
},
"images": { "auto_resize": true },  // downscale images before the model sees them
"tui":    { "sidebar": true, "thinking": false, "details": false }
```

- **`retry.max_delay`** (**ref**, default `600`): failed LLM requests — all request, stream, and network errors (HTTP 4xx and 5xx, including 400, 401, 429, etc., and timeouts) — are retried without limit. The wait starts at 2 s and doubles up to this cap. `esc esc` stops retrying. Only local setup failures or a context overflow that remains too large after compaction stop immediately and show the error.
- **Upstream retry hints** (**ref**, all default `true`): when multiple enabled sources provide a wait hint, ref applies strict **`header > body_field > text`** precedence (the higher-precedence source wins rather than taking the maximum across sources):
  - **`retry.respect_headers`** (default `true`): honors `retry-after-ms`, `retry-after`, and `x-ratelimit-reset-*` HTTP response headers.
  - **`retry.respect_body_fields`** (default `true`): honors structured retry fields in JSON/SSE error payloads (`retry_after`, `retry_after_ms`, `retryDelay`, etc.).
  - **`retry.parse_error_text`** (default `true`): extracts wait durations from free-form error messages and plain text.
  - **Account-pool / relay guidance**: if an upstream gateway or account pool rotates keys across accounts and forwards an underlying provider's long cooldown text (such as `"Please try again in 30m"`), set `retry.parse_error_text` (and/or `retry.respect_body_fields`) to `false`, or let the gateway's own `Retry-After` header override the inner message via header-first precedence.
- **`images.auto_resize`** (**ref**, default `true`): images from `read`, `webfetch` and pasted images are scaled and recompressed to sizes the models handle well. See [Tools](tools.md#images).
- **`tui`** (**ref**): initial state of three TUI toggles: `sidebar` (default shown), `thinking` (expand reasoning, `ctrl+x t`) and `details` (expand tool calls, `ctrl+x d`).

## MCP servers

```jsonc
"mcp": {
  "github": {
    "type": "local",
    "command": ["npx", "-y", "@modelcontextprotocol/server-github"],
    "environment": { "GITHUB_TOKEN": "{env:GITHUB_TOKEN}" },
    "cwd": "/path/to/dir",
    "timeout": 30000
  },
  "docs": {
    "type": "remote",
    "url": "https://mcp.example.com/mcp",
    "headers": { "Authorization": "Bearer {env:DOCS_TOKEN}" }
  },
  "old-server": { "enabled": false }
}
```

| Field | Meaning |
|---|---|
| `type` | `local` (also `stdio`) starts a process and talks over stdin/stdout. `remote` (also `http`, `sse`, `streamable-http`) uses Streamable HTTP. When missing, `url` means remote and `command` means local. |
| `command` | Local: the program and its arguments as an array. A string is split at spaces, and `args` is appended to it. On Windows, `npx` also finds `npx.cmd`. |
| `environment` | Local: extra environment variables (`env` also works). |
| `cwd` | Local: working directory of the process. |
| `url`, `headers` | Remote: endpoint and HTTP headers. |
| `timeout` | Milliseconds allowed for starting the server and listing its tools (default `30000`). Tool calls have no time limit; `esc esc` interrupts them. |
| `enabled` | `false` keeps the server configured but does not start it. A file that only sets `enabled` toggles a server defined in another file. |

MCP tools are offered to the model as `<server>_<tool>`, with characters other than letters, digits, `_` and `-` replaced by `_`. Use that name in `permission` and `delay`, for example `"github_*": "ask"`. The sidebar and `/mcp` show each server's status.

## Custom commands

A command is a prompt template that you run as `/name` in any interface.

```jsonc
"command": {
  "review": {
    "description": "Review the current diff",
    "template": "Review this diff and list problems:\n\n!`git diff`\n\nFocus on: $ARGUMENTS"
  },
  "fix-issue": {
    "description": "Fix a GitHub issue",
    "template": "Fix issue #$1 in repository $2."
  }
}
```

The template is expanded and the result is sent as your prompt:

- `$ARGUMENTS` becomes everything typed after the command name.
- `$1` to `$9` become single words. The highest-numbered placeholder in the template takes all remaining words.
- `` !`cmd` `` is replaced with the command's output. It runs in bash in the session directory, with a 30-second limit.
- When the template has no placeholder, the arguments are appended after a blank line.

`agent` and `model` are accepted for opencode compatibility but do not change anything yet: the prompt goes to the current session.

### Markdown commands

Commands can be markdown files in `command/` or `commands/` under the same directories as [markdown agents](#markdown-agents). The file name (without `.md`) is the command name, the body is the template, and the frontmatter can hold `description`:

```markdown
---
description: Review the current diff
---
Review this diff and list problems:

!`git diff`
```

## Instructions, context files and skills

**Context files** are added to the system prompt of every session:

1. `~/.config/opencode/AGENTS.md` and `~/.config/ref/AGENTS.md`
2. In every directory from the git root down to the working directory: `AGENTS.md`, or `CLAUDE.md` when there is no `AGENTS.md`
3. The files listed in `instructions`. Entries can be paths or globs, absolute, starting with `~`, or relative to the session directory. URLs are skipped.

```jsonc
"instructions": ["docs/CONTRIBUTING.md", "~/notes/style-*.md"]
```

**Skills** are directories containing a `SKILL.md` file whose frontmatter has a non-empty `description` (and an optional `name`, defaulting to the directory name). The system prompt lists each skill's name, description and path, and the model reads the `SKILL.md` with `read` when a task matches. ref scans skill roots in three tiers from lowest to highest priority (explicit `skills` > project > global; within each tier, `ref > opencode > .agents > .claude`):

1. **Global**: `~/.claude/skills`, `~/.agents/skills`, then `skill/` and `skills/` in the global config directories (`~/.config/opencode/` or `$OPENCODE_CONFIG_DIR`, followed by `~/.config/ref/`)
2. **Project** (from project root down to working directory): `.claude/skills`, `.agents/skills`, `.opencode/skill`, `.opencode/skills`, `.ref/skill`, `.ref/skills` in each directory
3. **Explicit**: the directories in `skills` (`"skills": ["path"]` or `"skills": {"paths": ["path"]}`), relative to the config file that lists them

When two skills have the same name, the one found later in this order wins.

## Full example

```jsonc
// ~/.config/ref/ref.json
{
  "model": "anthropic/claude-sonnet-4-5",
  "small_model": "anthropic/claude-haiku-4-5",

  "permission": {
    "bash": { "*": "ask", "git status*": "allow", "git diff*": "allow", "git log*": "allow", "rm *": "deny" },
    "webfetch": { "*": "allow" },
    "delete": "ask"
  },
  "delay": { "bash": 1 },
  "compaction": { "recommend": 0.5, "threshold": 0.85 },

  "agent": {
    "build": { "variant": "high" },
    "reviewer": {
      "description": "Reviews diffs and reports problems. Does not edit files.",
      "prompt": "{file:./prompts/reviewer.md}",
      "permission": { "edit": "deny" }
    }
  },

  "provider": {
    "anthropic": {
      "models": {
        "claude-sonnet-4-5": {
          "attachment": true,
          "reasoning": true,
          "limit": { "context": 200000, "output": 64000 },
          "variants": { "high": { "thinking": { "type": "enabled", "budgetTokens": 16000 } } }
        },
        "claude-haiku-4-5": { "limit": { "context": 200000, "output": 64000 } }
      }
    },
    "local": {
      "name": "Local vLLM",
      "options": { "baseURL": "http://localhost:8000/v1" },
      "models": { "qwen3-coder": { "limit": { "context": 131072, "output": 16384 } } }
    }
  },

  "mcp": {
    "github": {
      "type": "local",
      "command": ["npx", "-y", "@modelcontextprotocol/server-github"],
      "environment": { "GITHUB_TOKEN": "{env:GITHUB_TOKEN}" }
    }
  },

  "command": {
    "review": { "description": "Review the current diff", "template": "Review this diff:\n\n!`git diff`" }
  }
}
```
