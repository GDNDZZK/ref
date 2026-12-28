[English](configuration.md) · **简体中文**

# 配置

ref 兼容 [opencode](https://opencode.ai) 的配置格式，可直接加载已有 `opencode.json` 中的提供商、模型、智能体、权限、MCP 服务器和命令，并额外扩展了若干自有配置项（下文标注 **ref**）。

部分 opencode 配置项会被接受但不产生效果：`command.<name>.agent`、`command.<name>.model`、智能体的 `steps` 和 `maxSteps`，以及模型的 `limit.input`。智能体的 `mode` 仅用于一项特定用途（见[智能体](#智能体)）。

- [快速开始](#快速开始)
- [配置文件的读取位置](#配置文件的读取位置)
- [图形化配置编辑器与多方案](#图形化配置编辑器与多方案)
- [语法](#语法)
- [顶层配置项](#顶层配置项)
- [提供商与模型](#提供商与模型)
- [智能体](#智能体)
- [权限](#权限)
- [工具延迟](#工具延迟)
- [上下文压缩](#上下文压缩)
- [重试、图片与 TUI 默认值](#重试图片与-tui-默认值)
- [MCP 服务器](#mcp-服务器)
- [自定义命令](#自定义命令)
- [指令、上下文文件与技能](#指令上下文文件与技能)
- [完整示例](#完整示例)

## 快速开始

设置一个 API 密钥即可开始使用。当设置了下列任一环境变量且你未自行配置对应提供商时，ref 会自动添加该提供商并附带一份精简的内置模型列表：

| 变量 | 提供商 id | 内置模型 |
|---|---|---|
| `ANTHROPIC_API_KEY` | `anthropic` | `claude-sonnet-4-5`、`claude-opus-4-1`、`claude-haiku-4-5` |
| `OPENAI_API_KEY` | `openai` | `gpt-5`、`gpt-5-mini` |
| `DEEPSEEK_API_KEY` | `deepseek` | `deepseek-chat`、`deepseek-reasoner` |
| `OPENROUTER_API_KEY` | `openrouter` | `anthropic/claude-sonnet-4.5`、`openai/gpt-5` |

若使用其他兼容 OpenAI 的接口，请创建 `~/.config/ref/ref.json`：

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

## 配置文件的读取位置

所有存在的配置文件都会被加载并合并，后加载的覆盖先加载的。

1. **全局目录**，按以下顺序：
   - `~/.config/opencode/`（设置了 `$OPENCODE_CONFIG_DIR` 时使用该目录）
   - `~/.config/ref/`

   每个目录中依次读取 `opencode.json`、`opencode.jsonc`、`config.json`，再读取 `profiles.json` 中 `active` 指定的文件；未指定时依次读取 `ref.json` 和 `ref.jsonc` 两个文件。若设置了 `$XDG_CONFIG_HOME`，则替代 `~/.config`。
2. **显式指定的文件**：先 `$OPENCODE_CONFIG`，后 `$REF_CONFIG`。路径不存在时会产生警告。
3. **项目目录**，从 git 根目录（最近的包含 `.git` 的上级目录）一直到工作目录。若不在 git 仓库中，则只读取工作目录。每个目录中读取：
   `opencode.json`、`opencode.jsonc`、`.opencode/opencode.json`、`.opencode/opencode.jsonc`、`ref.json`、`ref.jsonc`、`.ref/ref.json`、`.ref/ref.jsonc`。

Markdown 智能体和命令从上述全局目录以及各级 `.opencode/` 和 `.ref/` 目录中加载（参见[Markdown 智能体](#markdown-智能体)和[Markdown 命令](#markdown-命令)）。

**文件合并方式：** 对象按键递归合并，其他值（字符串、数字、数组）会直接替换之前的值。有三类内容会从所有文件中累积收集而非替换：权限规则（按顺序追加）、`instructions` 和技能路径。

每次新建会话、执行 `/cd` 或 `/reload`（`/reload-config`，或在活跃方案上点击*重新加载*）时，都会重新读取配置。热重载成功后会就地更新运行中的会话（若智能体、模型或变体被移除则自动回退；刷新上下文限制；在不中断当前轮次的情况下于下一步重建系统提示词），同步 MCP 服务器（重试此前失败的服务器，关闭已移除、已禁用或配置变更的服务器），同时将变更广播给已连接的客户端。

遇到无效 JSON、未知的权限动作或缺少 `template` 等普通配置问题时，ref 可能跳过出错的文件或条目，并在客户端和[后端日志](cli.zh-CN.md#文件与目录)中提示警告。但[远程订阅](#远程订阅)的基线缺失或不一致时，编辑或加载可能被阻止。

## 图形化配置编辑器与多方案

在 `ref-gui` 或 `ref-web` 中，通过 `/config`（`/configuration`）、命令面板 → *配置*、侧边栏底部的配置按钮或*设置* → *编辑 ref.json…* 打开全局配置方案编辑器。选择方案查看或编辑不会启用它，点击*设为当前*才会更改 `profiles.json` 中的活跃方案。按 `ctrl+s`（macOS 上为 `cmd+s`）保存。若存在未保存的修改，关闭或切换方案前会提示确认。

- **可视化与 JSON 双模式。** *可视化*模式将全部配置项划分为六个分区（*通用*、*提供商与模型*、*智能体*、*权限与延迟*、*MCP 服务器*、*命令与技能*），提供提供商预设、模型与变体管理、内置智能体覆盖、有序权限规则表和工具延迟表；*JSON* 模式直接编辑原始 JSONC 文本。编辑操作基于未展开的原始 JSON 对象做无损补丁更新：未触碰的键、`extraBody` 以及 `{env:VAR}` / `{file:...}` 占位符均原样保留。密钥输入框默认掩码显示明文 API 密钥（`•••`）并支持显示/隐藏切换，同时保持 `{env:VAR}` 和 `{file:...}` 占位符明文可见，并在旁侧实时显示 `{VAR} 已设置` / `{VAR} 未设置` 状态徽标（展开后的真实密钥值绝不会发送给前端）。
- **JSON 预览。** 单行文件可能以缩进形式展示，仅用于阅读。复制预览或点击*编辑原文*均不会重新格式化文件。
- **配置方案。** 方案切换器读取 `~/.config/ref/profiles.json`，同时兼容旧版 `ref.json.<n>.bak` 文件。相对路径基于 `~/.config/ref/`（或 `$XDG_CONFIG_HOME/ref/`）解析，`~/` 基于用户主目录解析。移除外部方案只删除引用，不删除源文件；编辑时则会写入源文件。在方案顶层设置 `"$name"` 可指定显示名称。
- **覆盖提示。** 后加载的文件覆盖活跃方案时，编辑器可显示提示。你编辑的是单个未展开的文件，不是会话合并后的配置；重置某项不会移除其他配置层提供的值。

### 远程订阅

要保留原文件，选 *+ 新建* → *从 URL 订阅*；要绑定已有方案，选*订阅 URL*。**绑定新 URL 成功后会替换目标文件**，请先备份。订阅源能影响提供商地址、权限和 MCP 命令等设置，只订阅可信来源。建议使用 HTTPS；也支持 HTTP，但 URL 和配置可能被窃听或篡改。后端接受不超过 2 MiB 的 UTF-8 JSON/JSONC 对象，不跟随跨源重定向。

下例清单同时列出一个订阅和另一个活跃方案。编辑器会用标准 JSON 重写清单，不保留注释。仅手动添加一行订阅记录不能建立所需的订阅基线。

```jsonc
// ~/.config/ref/profiles.json（手写支持 JSONC；通过 UI 修改时以标准 JSON 重写）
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
      "interval_minutes": 60,      // 默认 60，最小 5
      "update_on_startup": true,   // 默认跟随 auto_update
    },
  ],
}
```

**保存不会解除订阅。** 磁盘上的方案文件由上次已接受的下载内容和本地已保存的结构修改合成。未修改的字段跟随订阅源；本地新增和覆盖会保留。删除订阅源中的某个字段后，即使源中再次出现该字段，本文件仍会将它排除。删除不同于设为 JSON `null`。数组及 `permission`、`delay` 等有序规则块按整体修改。本地注释和排版不会作为订阅修改保存。

**重置只改草稿。** 重置使用后端已有的最新候选内容；没有候选时用上次已接受的下载内容。预览不会联网拉取、写入文件或重载会话。

1. 重置某个已修改项，让它重新跟随订阅源，保留无关修改。若源中没有该键，重置后会省略该键，以便继承其他配置或使用缺省值，不会写入界面显示的默认值。必要时按提示重置整个字段。*全部重置*会先请求确认，再替换整个草稿，包括未保存的编辑。
2. 核对草稿。可撤销或重做重置、继续编辑，也可放弃草稿。**即使文字没变，也要保存。** 例如，你把 `retry.max_delay` 从 `60` 改为 `90` 后，订阅源也改成了 `90`；此时本地仍固定为 `90`，直到重置并保存。
3. 保存时后端会核对文件版本，按最终草稿重新计算修改。若保存前又编辑重置过的字段，可以形成新的覆盖。若要完全停止跟随订阅源，请点击*解除订阅*，保留当前文件而非待处理的下载内容。

**刷新订阅与热重载不同。** 保存、设为当前和后台更新都不会触发所有会话的热重载。新会话或后续发送提示时可能已使用保存的修改。

- `auto_update` 控制定时检查，非活跃方案也可更新。`update_on_startup` 单独控制启动检查；最近一分钟内检查过则跳过本次启动检查。
- 在非活跃订阅方案上点击*重新加载*只拉取该文件，不热重载会话；非活跃本地方案则从磁盘重读。执行 `/reload` 或在活跃方案上点击*重新加载*时，若活跃方案已订阅，会先尝试刷新它，再热重载会话与 MCP 服务器。拉取失败时保留原文件并提示警告。`reload_config` 工具只从磁盘加载，不拉取订阅。

**更新或保存失败时：**

- 与本地修改冲突的下载内容可被暂存为候选，不替换现用文件。可用*重置冲突项*一起处理，或选择*全部重置*，核对后再保存。若提示需要核实信任，重置不能代替授权，请独立核对目标地址和执行环境。有已保存的修改或待处理的候选时，换 URL 请另建订阅，或先备份并明确解除原订阅。
- 若文件版本过期或保存结果未确认，请先将草稿复制到私密位置，重新打开方案，核对已提交的内容后再操作。按需重新编辑并重置；仅复制文字无法保留待保存的重置操作。

**升级与恢复。** 停止旧后端，将配置目录和外部方案一起备份。将 `ref-server`、`ref`、`ref-gui` 和 `ref-web` 成套升级到协议 8，刷新已打开的 Web 页面。协议 7 客户端不能通过新后端编辑配置；跨版本控制仅限 `--status` 和 `--stop`。不要与旧后端共用这些文件：旧后端保存时可能解除订阅。

`subscriptions-state.json` 不只记录检查时间和错误，还可能包含下载的配置、本地修改和候选内容。清单、方案文件、状态、事务日志和备份可能含令牌或密钥，请妥善保密。不要公开它们、绕过编辑器修改受管文件，或删除锁和恢复文件。

符合条件的 rc.11 记录在文件有效且与原记录的 SHA-256 一致时迁移，初始不带本地覆盖。迁移后首次刷新不带旧的缓存校验头。已解除订阅的文件仍是本地文件。请保留升级前的备份，不要带着已迁移的订阅绑定直接降级。

缺少可靠摘要、外部修改（即使只改排版）、权限不安全或状态损坏，都可能阻止迁移或编辑。请先保留现有文件，检查权限，从同一时点的可信备份成套恢复配置和状态。只有后端仍能加载活跃配置以读取代理设置，且能校验并更新订阅状态表时，才可考虑另建可信订阅。活跃文件被外部修改或状态表损坏也可能阻止新建。不要猜测基线或删除状态来强制刷新。

## 语法

- **JSONC**：所有文件都允许 `//` 和 `/* */` 注释以及尾随逗号。
- **`{env:VAR}`**：任意字符串中的这个写法会被替换为该变量的值，变量未设置时替换为空字符串。
- **`{file:path}`**：替换为该文件去除首尾空白后的内容。`~` 和相对路径基于包含该引用的配置文件所在目录解析。文件无法读取时会产生警告并替换为空字符串。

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

## 顶层配置项

| 键 | 类型 | 默认值 | 含义 |
|---|---|---|---|
| `$name` | string | 无 | **ref** 可选的配置方案名称，显示在图形化配置切换器中。 |
| `model` | `"provider/model"` 或 `"provider/model#variant"` | 第一个已配置的模型 | 未设置模型的智能体使用的默认模型（及可选默认变体；桌面 GUI 与 Web 界面配置面板均提供联动的 `model#variant` 选择器）。 |
| `small_model` | `"provider/model"` 或 `"provider/model#variant"` | 会话模型（不继承其推理变体） | 仅用于自动生成会话标题（桌面 GUI 与 Web 界面配置面板均提供联动变体选择器）。标题须通过专用 `set_title` 工具调用提交，纯文本回复会被忽略。 |
| `default_agent` | string | `"build"` | 新会话使用的智能体。 |
| `proxy` | string、`false` 或 `null` | `"system"` | **ref** 全局出站代理，由未单独配置的提供商、`webfetch` 和远程 MCP 服务器（本地回环 MCP 始终直连）继承。支持 `"system"`、`"none"` / `"direct"` / `false`，或 `http(s)` / `socks4(a)` / `socks5(h)` 代理地址。 |
| `provider` | object | 根据环境变量添加的内置提供商 | [提供商与模型](#提供商与模型)。 |
| `enabled_providers` | string[] | 全部 | 只加载这些提供商 id。 |
| `disabled_providers` | string[] | 无 | 跳过这些提供商 id。 |
| `agent` | object | 内置智能体 | [智能体](#智能体)。也接受旧名称 `mode`。 |
| `permission` | string 或 object | 全部允许 | [权限](#权限)。 |
| `tools` | object | | opencode 旧写法：`{"bash": false}` 用于禁用指定工具。 |
| `delay` | object 或 number | 无延迟 | **ref** [工具延迟](#工具延迟)。 |
| `compaction` | object | 90% 时自动压缩 | **ref** [上下文压缩](#上下文压缩)。 |
| `retry` | object | `max_delay` 600，提示开关均为 `true` | **ref** [重试](#重试图片与-tui-默认值)。 |
| `images` | object | `{"auto_resize": true}` | **ref** [图片](#重试图片与-tui-默认值)。 |
| `tui` | object | | **ref** [TUI 默认值](#重试图片与-tui-默认值)。 |
| `update` | object | `{"check": "startup", "prerelease": false, "auto_download": false}` | **ref** 内置更新检查配置：`check`（`"startup"` \| `"manual"` \| `"off"`）、`prerelease`（是否包含预发布版）与 `auto_download`（是否自动下载）。 |
| `mcp` | object | 无 | [MCP 服务器](#mcp-服务器)。 |
| `command` | object | 无 | [自定义命令](#自定义命令)。 |
| `instructions` | string[] | 无 | 额外的指令文件或 glob。 |
| `skills` | string[] 或 `{"paths": [...]}` | 无 | 额外的技能目录。 |

## 提供商与模型

```jsonc
"provider": {
  "<provider id>": {
    "name": "Display name",                  // 默认：id
    "npm": "@ai-sdk/openai-compatible",      // 决定使用哪种 API，见下文
    "api": "chat",                           // 覆盖 npm："chat" | "responses" | "anthropic"
    "env": ["MY_KEY", "MY_OTHER_KEY"],       // 从这些环境变量读取 API 密钥
    "options": {
      "baseURL": "https://example.com/v1",
      "apiKey": "{env:MY_KEY}",
      "headers": { "X-Org": "acme" },
      "setCacheKey": true,
      "chunkTimeout": 300000,
      "proxy": "system"
    },
    "whitelist": ["model-a"],                // 只使用这些模型
    "blacklist": ["model-b"],                // 不使用这些模型
    "models": { /* 见下文“模型字段” */ }
  }
}
```

### API 选择

ref 支持三种 API。除非设置了 `api`，否则根据 `npm` 选择：

| `npm` | API |
|---|---|
| `@ai-sdk/anthropic`、`@ai-sdk/google-vertex/anthropic` | Anthropic Messages |
| `@ai-sdk/openai`、`@ai-sdk/azure` | OpenAI Responses |
| 其他值或未设置 | OpenAI Chat Completions |

`api` 可取 `chat`（也可写 `openai-chat`、`openai-compatible`、`completions`、`chat-completions`）、`responses`（也可写 `openai-responses`、`openai`）和 `anthropic`（也可写 `messages`、`anthropic-messages`）。若 `api` 为 `http(s)://` URL（models.dev 文件即采用这种写法），则改为将其当作 base URL。

### 提供商字段

| 字段 | 含义 |
|---|---|
| `options.baseURL` | API 的 base URL（也可写 `baseUrl` 和 `base_url`）。id 为 `anthropic`、`openai`、`deepseek` 和 `openrouter` 时有默认值。 |
| `options.apiKey` | API 密钥（也可写 `api_key`）。 |
| `env` | `apiKey` 为空时，按顺序使用此列表中第一个非空环境变量。四个内置 id 默认使用各自的常规变量；`@ai-sdk/anthropic` / `@ai-sdk/openai` 还会回退到 `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`。 |
| `options.headers` | 每个请求附加的 HTTP 头。 |
| `options.setCacheKey` | 发送按会话区分的提示词缓存键。默认：Responses API 和 `api.openai.com` 开启。 |
| `options.chunkTimeout` | 等待下一个流式数据块的毫秒数，超时后重试请求。默认 `300000`。 |
| `options.proxy` | **ref** 按提供商覆盖的代理策略。默认：继承顶层 `proxy`（未设置、`null`、`""` 或 `"inherit"` 时生效）。设为 `"system"` 时显式跟随 OS 系统代理与 `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY`/`NO_PROXY`；设为 `"none"`、`"direct"` 或 `false` 时禁用代理并直连；也可填写自定义代理 URL，支持 `http://`、`https://`、`socks5://`、`socks5h://`、`socks4://` 和 `socks4a://`（支持可选 `user:pass@` 认证与 `{env:VAR}` 展开）。使用 `socks5h://` 或 `socks4a://` 时通过代理端解析 DNS，`socks5://` / `socks4://` 在本地解析 DNS；代理设置对 `localhost`、`127.0.0.1` 和 `::1` 同样生效，不做特殊绕过。 |
| `whitelist` / `blacklist` | 按键过滤 `models`。 |

### 模型字段

```jsonc
"models": {
  "some-model": {
    "id": "vendor/some-model-2026",     // 发送给 API 的 id（默认：键名）
    "name": "Some Model",               // 显示名称（默认：键名）
    "limit": {
      "context": 200000,                // 上下文窗口 token 数（默认 128000）
      "output": 32000,                  // 最大输出 token 数
      "input": 180000,                  // 为兼容 opencode 而接受，不使用
      "compact": 120000,                // ref：建议的压缩点（token 数）
      "threshold": 0.8                  // ref：该模型的自动压缩点（比例；大于 1 时为 token 数）
    },
    "attachment": true,                 // 接受图片（或 "modalities": {"input": ["text", "image"]}）
    "reasoning": true,                  // 推理模型（也可写 "thinking"）
    "temperature": 0.7,                 // 只发送数字；opencode 的 `true` 会被忽略
    "top_p": 0.9,
    "headers": { "X-Model": "1" },
    "options": { "reasoningEffort": "medium" },
    "variants": {
      "high": { "reasoningEffort": "high" },
      "off":  { "disabled": true }      // 移除该变体
    },
    "disabled": false                   // true 表示移除该模型
  }
}
```

模型写作 `provider/model`，带变体时写作 `provider/model#variant`（例如 `--model openai/gpt-5#high`）。在 TUI 中按 `ctrl+t` 可在模型的各个变体之间切换。

### 请求选项

`options` 会加入请求体。键名按 opencode 的习惯使用 camelCase，发送给 API 时转换为 snake_case，例如 `reasoningEffort` 变为 `reasoning_effort`。对象按以下顺序合并，后者优先：

1. 模型的 `options`
2. 智能体的 `options`，以及智能体上所有无法识别的键
3. 选中的变体

例如，`{"thinking": {"type": "enabled", "budgetTokens": 16000}}` 在 Anthropic API 上开启扩展思考。在 Responses API 上，`{"reasoningEffort": "high", "reasoningSummary": "auto"}` 会设置 `reasoning.effort` 和 `reasoning.summary`。

`extraBody`（或 `body`）按原样合并到请求体中，不转换键名。用于必须保持原有拼写的字段。

### 会话使用哪个模型

新会话优先使用其智能体的 `model`（及其 `variant`）；智能体未设置时使用顶层 `model`，再没有则使用第一个提供商的第一个模型。命令行参数 `--model` 与模型选择器（`ctrl+x m` 或 `/models`）只为当前会话固定模型：执行 `/reload` 时，未固定模型的会话会跟随智能体或顶层默认模型的变化而更新，而手动固定了模型的会话会保留所选模型（除非该模型已从配置中移除）。

## 智能体

智能体由一段系统提示词和一组设置（默认模型、权限和延迟）组成。每个会话运行一个智能体。在 TUI 中按 `tab` 切换智能体，按 `ctrl+x a` 打开智能体列表。

### 内置智能体

| 智能体 | 用途 | 限制 |
|---|---|---|
| `build` | 默认智能体，拥有全部工具权限。 | 可以创建和关闭其他会话（`can_spawn`）。 |
| `plan` | 分析与规划（仅可创建/编辑 `.md` 文件）。 | `edit`/`write` 仅放行 `*.md`/`*.MD`（不含配置/智能体/指令/技能文件）；禁止 `delete`；`bash` 需经询问。 |
| `general` | 在独立会话中执行多步骤任务。 | 无。 |
| `explore` | 快速、只读地探索代码库。 | 禁止 `edit`、`write`、`delete`。 |
| `ref` | 内置自配置助手，负责管理 `ref.json`、技能、MCP 服务器、提供商、权限、延迟、智能体与命令。 | `mode: all`；默认启用 `question`、`reload_config` 和 `mcp_status`。 |
| `compaction` | 隐藏。在会话压缩时撰写摘要。 | 不能运行会话。 |

定义一个同名智能体即可修改内置智能体，且只有你设置的字段会改变。`"disable": true` 会移除该智能体。为 `compaction` 设置 `model` 后，摘要会使用该模型而非当前会话的模型。

### 智能体字段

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

| 字段 | 默认值 | 含义 |
|---|---|---|
| `description` | `""` | 提供给能创建会话的智能体，让它们知道何时选用该智能体；未设置 `display_description` 时也显示在智能体列表中。 |
| `display_description` | | **ref** 在 TUI、GUI 和 Web UI 中代替 `description` 显示；模型仍只看到 `description`。为空或仅含空白时回退到 `description`。 |
| `prompt` | `""` | 智能体提示词，放在系统提示词的开头。通常用 `{file:...}` 把它放在单独的文件里。 |
| `model`、`variant` | | 使用此智能体的会话的默认模型。 |
| `temperature`、`top_p` | | 采样参数。 |
| `options` | | 合并到模型选项之上的请求选项（参见[请求选项](#请求选项)）。智能体上无法识别的键也会被当作选项。 |
| `permission` | | 在全局规则之后检查，因此优先级更高。 |
| `delay` | | 在全局延迟之前检查的延迟规则。 |
| `creatable` | `true` | **ref** 允许其他会话创建使用此智能体的会话。 |
| `can_spawn` | `false`（`build` 为 `true`） | **ref** 为智能体提供 `create_session`、`resume_session` 和 `close_session` 工具。也可写 `spawn`。 |
| `color` | | 智能体名称在 TUI 中的颜色。 |
| `hidden` | `false` | 不在 TUI 中列出，也不提供给其他会话。 |
| `mode` | | opencode 的 `primary` / `subagent` / `all`。ref 不按 mode 限制智能体；仅当没有 `build` 智能体、也没有有效的 `default_agent` 时才有用：第一个不是 `subagent` 且未隐藏的智能体成为默认智能体。 |
| `disable` | `false` | 移除该智能体（也可写 `disabled`）。 |

`steps` 和 `maxSteps` 会被接受并忽略。

### Markdown 智能体

智能体也可以用 Markdown 文件定义。去掉 `.md` 的文件名是智能体名称，正文是提示词，frontmatter 中写其他字段：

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

ref 在 `~/.config/opencode/`、`~/.config/ref/` 以及每个项目的 `.opencode/` 和 `.ref/` 目录下的 `agent/`、`agents/`、`mode/` 和 `modes/`（包括子目录）中查找这些文件。位于 `mode/` 或 `modes/` 下的文件成为 `primary` 智能体。frontmatter 支持 `key: value` 键值对、带引号的字符串、数字、布尔值、`[a, b]` 和 `- item` 列表、`|` 和 `>` 多行块文本，以及通过缩进表示的嵌套映射。

## 权限

每次工具调用在运行前都会按权限规则检查，结果是以下之一：

- `allow`：运行。
- `ask`：由界面提示确认。`ctrl+enter`（macOS 上为 `cmd+enter`，TUI 中亦可用 `ctrl+y`）允许本次调用，`ctrl+shift+enter`（macOS 上为 `cmd+shift+enter`，TUI 中亦可用 `ctrl+s`）在本会话剩余时间内允许该工具的所有调用，`esc` 拒绝。
- `deny`：拒绝。模型会收到错误并继续工作。

`auto`、`yes` 和 `true` 也表示 allow；`confirm` 和 `prompt` 表示 ask；`reject`、`no` 和 `false` 表示 deny。

```jsonc
"permission": {
  "*": "allow",
  "bash": { "*": "ask", "git status*": "allow", "git diff*": "allow", "rm *": "deny" },
  "edit": { "*": "allow", "*.lock": "deny" },
  "webfetch": { "*": "ask", "https://docs.rs/*": "allow" },
  "mcp_github_*": "ask"
}
```

`"permission": "ask"` 对所有工具应用同一个动作。

**模式匹配规则。** 键为工具名，可以是 glob（`*` 和 `?`），例如 `mcp_*`。工具下的模式与以下对象匹配：

| 工具 | 匹配对象 |
|---|---|
| `bash` | 命令 |
| `read`、`edit`、`write`、`delete`、`grep`、`find` | 模型写出的 `path` 参数（相对或绝对路径） |
| `webfetch` | URL |
| 其他工具（MCP、跨会话） | 无：只有 `"*"` 生效 |

以 ` *` 结尾的模式也匹配不带参数的命令：`"git *"` 既匹配 `git log`，也匹配 `git`。

**顺序。** 规则按书写顺序跨所有文件检查，最后一条匹配的规则生效。智能体规则在全局规则之后检查，因此智能体的规则优先于全局规则。没有规则匹配时允许调用。

**Markdown 图片预览。** GUI 或 WebUI 显示正常结束的助手回答时，`ref-server` 可自动加载其中的 Markdown 图片，历史回答也一样。本地文件在**服务器**上，相对路径以当前会话工作目录为准。输入路径和解析出的实际目标都要通过 `read` 检查，**工作目录外的文件也适用相同规则**。默认允许意味着查看会话的普通前端也可能看到这些图片。只读观察者不能请求新预览。

公网 HTTPS 图片每一跳都要通过 `webfetch` 检查，包括跳转到其他域名。每个被请求的站点都能看到服务器出口 IP、访问时间和发给它的 URL（含查询参数）。普通链接不会触发预览。

只有配置为 `allow` 或默认允许时才会预览。`ask` 和 `deny` 均阻止加载，不弹确认框，也不沿用会话中对工具的“总是允许”。例如 `"permission": { "read": "ask", "webfetch": "deny" }` 可阻止两类预览，除非被后续规则或智能体规则覆盖。这些设置也会影响工具本身。

**工具别名。** opencode 的工具名会映射到 ref 的对应工具：`edit` 涵盖 `edit`、`write` 和 `delete`；`write`、`patch`、`multiedit` 和 `apply_patch` 涵盖 `write` 和 `edit`；`glob`、`list` 和 `ls` 对应 `find`；`shell` 对应 `bash`；`fetch` 和 `web_fetch` 对应 `webfetch`。

**`question` 工具。** `question` 默认仅对内置的 `build`、`plan` 和 `ref` 智能体允许，对其他所有智能体（包括自定义智能体）均拒绝，因此这些智能体不会获得该工具。全局 `permission` 里的任何 `question` 规则（无论是否带模式）或 `"*"` 规则都会关闭这一按智能体区分的默认策略并对所有智能体生效；智能体自己 `permission` 里的规则优先于两者。`"ask"` 表示先请求权限，再显示问题。例如 `"agent": {"general": {"permission": {"question": "allow"}}}` 让 `general` 可以提问。参见 [question](tools.zh-CN.md#question)。

**`reload_config` 与 `mcp_status`。** 默认情况下，这两个配置管理工具仅对内置的 `ref` 智能体允许，对其他所有内置和自定义智能体均拒绝（即不会提供给模型）。与 `question` 一样，全局 `permission` 中匹配该工具或 `"*"` 的规则会覆盖默认策略并对所有智能体生效，而智能体自身的 `permission` 规则优先于两者。

**禁用的工具。** 当一个工具的最后一条 `"*"` 规则是 `deny`，并且没有模式规则允许或询问它时，该工具不会提供给模型。旧写法 `"tools": {"bash": false}` 效果相同。

## 工具延迟

**ref** 工具延迟使 ref 在运行工具调用前等待一段时间，以便你先审阅内容。界面会显示倒计时：*立即执行*（`ctrl+enter`，macOS 上为 `cmd+enter`，TUI 中亦可用 `ctrl+y`）可跳过剩余等待并立即运行，按 `esc` 则取消该调用。

```jsonc
"delay": { "*": 0, "bash": 2, "delete": 5, "mcp_*": 1 }
```

键是工具名 glob，值是秒数。最后一个匹配的键生效。`"delay": 3` 对所有工具生效。智能体的 `delay` 优先检查：只要其中有键匹配，就不再使用全局设置。

## 上下文压缩

**ref** 当对话接近或填满模型的上下文窗口时，ref 会触发压缩：`compaction` 智能体撰写摘要，后续请求发送摘要而非较早的消息。如果会话当前有非空待办清单，压缩时会将该清单附在摘要末尾，并标注其中条目可能已落后于摘要。完整历史仍保留在会话与界面中，压缩发生的位置会显示一条分隔线。

```jsonc
"compaction": {
  "auto": true,        // 到达 `threshold` 时自动压缩（默认 true）
  "recommend": 0.6,    // 告诉模型应当压缩的点（默认 0.6）
  "threshold": 0.9     // 自动压缩点（默认 0.9）
}
```

不大于 `1` 的值表示上下文窗口的比例，更大的值表示 token 数。模型的 `limit.compact` 会覆盖该模型的 `recommend`；模型的 `limit.threshold` 会覆盖该模型的 `threshold`（取值含义相同）。

模型可通过 `context_window` 工具查看这两个点，并可以用 `compact_context` 自行压缩。你也可以随时用 `ctrl+x c` 或 `/compact` 压缩。

## 重试、图片与 TUI 默认值

```jsonc
"retry":  {
  "max_delay": 600,            // 秒；重试退避的上限
  "respect_headers": true,     // 遵守 Retry-After / x-ratelimit-reset-* 响应头
  "respect_body_fields": true, // 遵守 JSON/SSE 错误载荷中的结构化重试字段
  "parse_error_text": true     // 从错误文本中提取重试等待时间
},
"images": { "auto_resize": true },  // 在模型看到图片之前缩小图片
"tui":    { "sidebar": true, "thinking": false, "details": false }
```

- **`retry.max_delay`**（**ref**，默认 `600`）：所有请求、流式传输与网络错误（HTTP 4xx 与 5xx，包括 400、401、429 等，以及超时）都会无限重试。等待时间从 2 秒开始，每次翻倍，直到这个上限。按 `esc esc` 可停止重试。只有本地配置/初始化失败，或上下文溢出在压缩后仍然超出限制时，才会立即停止并显示错误。
- **上游重试等待提示**（**ref**，默认均为 `true`）：当多个已启用的来源同时提供等待提示时，ref 严格按 **`header > body_field > text`**（响应头 > 响应体字段 > 错误文本）的优先级选取，而不是在多个来源之间取最大值：
  - **`retry.respect_headers`**（默认 `true`）：遵守 HTTP 响应头中的 `retry-after-ms`、`retry-after` 和 `x-ratelimit-reset-*`。
  - **`retry.respect_body_fields`**（默认 `true`）：遵守 JSON/SSE 错误载荷中的结构化字段（`retry_after`、`retry_after_ms`、`retryDelay` 等）。
  - **`retry.parse_error_text`**（默认 `true`）：从自由格式的错误消息和纯文本中提取等待时长。
  - **号池 / 中转代理建议**：如果上游号池或代理会自动轮换账号，但错误响应体或错误文本中仍透传了底层服务商的长冷却提示（例如 `"Please try again in 30m"`），建议将 `retry.parse_error_text`（按需也可将 `retry.respect_body_fields`）设为 `false`，或由网关返回自己的 `Retry-After` 响应头，借助响应头优先规则覆盖内层消息文本。
- **`images.auto_resize`**（**ref**，默认 `true`）：通过 `read`、`webfetch` 获取的图片和粘贴的图片会被缩放并重新压缩到模型易于处理的尺寸。参见[图片](tools.zh-CN.md#图片)。
- **`tui`**（**ref**）：三个 TUI 开关的初始状态：`sidebar`（默认显示）、`thinking`（展开推理内容，`ctrl+x t`）和 `details`（展开工具调用，`ctrl+x d`）。

## MCP 服务器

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

| 字段 | 含义 |
|---|---|
| `type` | `local`（也可写 `stdio`）启动本地进程并通过 stdin/stdout 通信；`remote`（也可写 `http`、`sse`、`streamable-http`）使用 Streamable HTTP。未设置时，有 `url` 视为 `remote`，有 `command` 视为 `local`。 |
| `command` | local：程序及其参数组成的数组。如果是字符串，会按空格拆分，并在后面追加 `args`。在 Windows 上，`npx` 也能找到 `npx.cmd`。 |
| `environment` | local：额外的环境变量（也可写 `env`）。 |
| `cwd` | local：进程的工作目录。 |
| `url`、`headers` | remote：接口地址和 HTTP 头。 |
| `timeout` | 启动服务器并列出其工具的允许时间，单位毫秒（默认 `30000`）。工具调用无时间限制，可用 `esc esc` 中断。 |
| `enabled` | `false` 表示保留配置但不启动服务器。仅设置 `enabled` 的文件可用于开关另一个文件中定义的服务器。 |

MCP 工具以 `<server>_<tool>` 的名称提供给模型，字母、数字、`_` 和 `-` 以外的字符会被替换为 `_`。在 `permission` 和 `delay` 中也应使用这个名称，例如 `"github_*": "ask"`。侧边栏和 `/mcp` 会显示每个服务器的状态。

## 自定义命令

命令是一个提示词模板，在任意界面中以 `/name` 运行。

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

模板展开后，结果作为你的提示词发送：

- `$ARGUMENTS` 替换为命令名之后输入的全部内容。
- `$1` 到 `$9` 替换为单个词。模板中编号最大的占位符获取剩余的所有词。
- `` !`cmd` `` 替换为命令的输出。命令在会话目录中用 bash 运行，限时 30 秒。
- 模板中没有占位符时，参数追加在一个空行之后。

`agent` 和 `model` 为兼容 opencode 而接受，但目前不起作用：提示词会发送到当前会话。

### Markdown 命令

命令也可以定义为 Markdown 文件，放在与 [Markdown 智能体](#markdown-智能体)相同目录下的 `command/` 或 `commands/` 中。文件名（不含 `.md`）是命令名，正文是模板，frontmatter 中可以写 `description`：

```markdown
---
description: Review the current diff
---
Review this diff and list problems:

!`git diff`
```

## 指令、上下文文件与技能

**上下文文件**会加入每个会话的系统提示词：

1. `~/.config/opencode/AGENTS.md` 和 `~/.config/ref/AGENTS.md`
2. 从 git 根目录到工作目录的每个目录中的 `AGENTS.md`；没有 `AGENTS.md` 时使用 `CLAUDE.md`
3. `instructions` 中列出的文件。条目可以是路径或 glob，可以是绝对路径、以 `~` 开头，或相对于会话目录。URL 会被跳过。

```jsonc
"instructions": ["docs/CONTRIBUTING.md", "~/notes/style-*.md"]
```

**技能**是包含 `SKILL.md` 文件的目录，`SKILL.md` 的 frontmatter 中包含非空 `description`（以及可选的 `name`，省略时默认为目录名）。系统提示词会列出每个技能的名称、描述和路径，任务匹配时模型用 `read` 读取对应的 `SKILL.md`。ref 按从低到高的三层顺序扫描技能目录（显式 `skills` > 项目 > 全局；同级内 `ref > opencode > .agents > .claude`）：

1. **全局**：`~/.claude/skills`、`~/.agents/skills`，随后是全局配置目录（先 `~/.config/opencode/` 或 `$OPENCODE_CONFIG_DIR`，后 `~/.config/ref/`）中的 `skill/` 和 `skills/`
2. **项目**（从项目根目录到工作目录）：每个目录中的 `.claude/skills`、`.agents/skills`、`.opencode/skill`、`.opencode/skills`、`.ref/skill`、`.ref/skills`
3. **显式配置**：`skills` 中列出的目录（`"skills": ["path"]` 或 `"skills": {"paths": ["path"]}`），相对于列出它们的配置文件

两个技能同名时，按此顺序后找到的覆盖先找到的。

## 完整示例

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
