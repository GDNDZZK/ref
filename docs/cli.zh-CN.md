[English](cli.md) · **简体中文**

# 命令行

- [`ref`](#ref)
- [`ref-gui`](#ref-gui)
- [`ref-web`](#ref-web)
- [`ref-server`](#ref-server)
- [在另一台机器上运行后端](#在另一台机器上运行后端)
- [文件与目录](#文件与目录)
- [环境变量](#环境变量)

## `ref`

终端界面。

```
ref [PATH] [options]
```

| 选项 | 含义 |
|---|---|
| `PATH` | 新会话的默认目录（默认：当前目录）。 |
| `-c`, `--continue` | 继续此目录最近的会话（没有历史会话时发出警告）。 |
| `-s`, `--session ID` | 按 id 打开运行中或历史中的会话。 |
| `-w`, `--watch` | 所有运行中后台会话的分屏视图，不创建会话。 |
| `--agent NAME` | 为新会话预先选择的智能体。 |
| `--model provider/model[#variant]` | 为新会话预先选择的模型，不会为后续会话记住。 |
| `-p`, `--prompt TEXT` | 立即创建会话并发送这条提示。 |
| `--server ws://host:port` | 连接到指定后端，而不是查找或启动本地后端。 |
| `--token T` | `--server` 使用的令牌。 |
| `--mock` | 连接内置的假后端运行（用于开发）。 |
| `-V`, `--version`, `-h`, `--help` | 版本和帮助。 |

不带 `-c`、`-s`、`-w` 或 `-p` 时，`ref` 启动后停留在空白欢迎页，不自动创建会话；发送第一条提示（或运行 `/new`）时再按预先选定的目录、智能体、模型和变体创建会话。当前目录没有已保存会话时传入 `-c` 会发出警告，而不是新建会话。

不带 `--server`（且 `tui.json` 中未保存默认后端）时，`ref` 会在实例文件（见下文）中查找运行中的后端并连接。如果没有，它才按需从 `ref` 所在目录（或 `PATH`）启动 `ref-server`，使用随机空闲端口和 `--idle-timeout 0`，这样最后一个 `ref` 断开后后端就会退出。传入 `--server` 或保存了默认后端时，会跳过本地 `ref-server` 启动。本地拉起的后端退出时，正在运行的轮次也随之停止；想在没有窗口时让会话继续运行，请自行启动 `ref-server`（见下文）。

## `ref-gui`

桌面图形界面，详见[桌面 GUI](gui.zh-CN.md)。

```
ref-gui [DIR] [options]
```

| 选项 | 含义 |
|---|---|
| `DIR` | 新建会话的默认目录（默认：当前目录）。 |
| `-c`, `--continue` | 继续此目录最近的会话。 |
| `-s`, `--session ID` | 按 id 打开运行中或历史中的会话。 |
| `-w`, `--watch` | 启动即进入所有运行中后台会话的分屏视图。 |
| `--agent NAME` | 新建会话默认使用的智能体。 |
| `--model provider/model[#variant]` | 新建会话默认使用的模型。 |
| `--goal TEXT` | 会话初始目标文本（仅在启动创建或附加会话时生效）。 |
| `--goal-file PATH` | 附加目标文件（可重复传入；相对路径基于 `DIR` 解析，`~` 由服务端展开）。 |
| `--server ws://host:port` | 连接指定的后端，而不是查找或启动本地后端。 |
| `--token T` | `--server` 使用的令牌，必须与 `--server` 一起使用。 |
| `--mock` | 使用私有的假后端（用于开发），不能与 `--server` 同时使用。 |
| `-V`, `--version`, `-h`, `--help` | 版本和帮助。 |

不带 `-c` 或 `-s` 时，`ref-gui` 打开后进入空白工作区（*未打开会话*），不会自动创建会话；`DIR`、`--agent` 和 `--model` 作为在窗口内手动新建会话时的默认值（选择其他文件夹新建会话后会同步更新工作区默认目录）。配置了 `--server` 或在 `gui.json` 中保存了默认 `backendUrl` 时，会跳过本地 `ref-server` 启动。隐藏参数 `--smoke` 在未传会话参数时输出 `ready`，带 `-c` / `-s` 时输出 `attached <id>`，并以退出码 0 退出。

## `ref-web`

Web 界面服务器，作用见 [Web 界面](web.zh-CN.md)。

```
ref-web [DIR] [options]
```

| 选项 | 含义 |
|---|---|
| `DIR` | 新建会话的默认目录（默认：当前目录）。不带 `?session=<id>` 打开页面时进入空白工作区，不会自动创建会话。 |
| `--port N` | 监听端口（1–65535）。未指定时从 10000–65535 中随机选取空闲端口，并优先尝试上次使用的端口，使地址保持不变。 |
| `--host ADDR` | 监听地址（默认 `127.0.0.1`）。其他地址会向网络开放 `ref-web`，并默认使用自签名证书启用 HTTPS；加 `--no-tls` 改用普通 HTTP。 |
| `--no-tls` | 即使在非回环 `--host` 上也只提供普通 `http://`（例如放在反向代理后面时）。在回环 `--host` 上为空操作且无提示。 |
| `--key KEY` | 浏览器登录用的密钥，至少 16 个字符，不写入磁盘。也可通过环境变量 `REF_WEB_KEY` 给出，避免出现在进程列表中。默认使用登录 token。见[登录](web.zh-CN.md#登录)。 |
| `--observer-key KEY` | 浏览器只读观察者登录密钥，至少 16 个字符且不能与 `--key` 相同，不写入磁盘。也可通过环境变量 `REF_WEB_OBSERVER_KEY` 给出。默认使用保存在 `<state 目录>/web/observer-token` 中的随机观察者 token（使用 `--server` 且未传 `--observer-token` 时禁用）。启用时会同时打印 `full:` 和 `read-only:` 两行地址。 |
| `--no-open` | 不打开浏览器。 |
| `--server ws://host:port` | 连接指定的后端，而不是查找或启动本地后端。 |
| `--token T` | `--server` 所指后端的令牌（不是浏览器的密钥，浏览器密钥见 `--key`），必须与 `--server` 一起使用。 |
| `--observer-token T` | `--server` 所指后端的只读观察者令牌（将 `--server` 与 `--observer-key` 配合使用时必填；配合 `--server` 省略时禁用观察者模式）。也可通过环境变量 `REF_WEB_OBSERVER_TOKEN` 给出。 |
| `--mock` | 使用私有的假后端（用于开发），不能与 `--server` 同时使用。 |
| `-V`, `--version`, `-h`, `--help` | 版本和帮助。 |

对于全权限用户，`--server` 设置的是默认后端，并非访问限制。Web 登录成功后，浏览器可通过加密通道让 `ref-web` 连接已保存的后端（`ref.backend.v1`）或[临时指定的 `?server=` 目标](web.zh-CN.md#连接)。未覆盖默认值且未传 `--server` 时，普通自动模式会查找或启动本地后端。Web 观察者不能覆盖默认值，自动模式下只使用正在运行的后端，不启动也不保活。

未传 `--key` 时，浏览器登录密钥保存在 `<state 目录>/web/login-token`；未传 `--observer-key` 时，只读密钥保存在 `<state 目录>/web/observer-token`（传入 `--server` 但未传 `--observer-token` 时除外）。不要把它们当作后端令牌。**即使 WebSocket 已加密，普通 HTTP 上的聊天图片 GET 和取图凭据仍是明文。** 在不可信网络上请使用经过验证的 HTTPS，并单独保护到后端的链路。

## `ref-server`

后端。通常不需要手动启动，但也可以手动启动，例如在没有窗口的情况下保持会话运行，或从另一台机器连接。

```
ref-server [options]
```

| 选项 | 含义 |
|---|---|
| `--port N` | 端口。未设置或为 `0` 时在 10000–65535 中随机选择空闲端口。 |
| `--host ADDR` | 绑定地址。默认 `127.0.0.1`；允许非回环主机时为 `0.0.0.0`。 |
| `--allow-host H` | 允许连接的主机或 IP。可重复指定，也可用逗号分隔；`*` 允许任意主机。默认：`127.0.0.1`、`::1`、`localhost`。 |
| `--idle-timeout S` | 最后一个客户端断开后继续运行的秒数。`0` 立即退出，`-1`（默认）永不退出。从第一次连接之后才开始计算。 |
| `--token T` | 客户端连接时必须发送的密钥。默认随机生成，保存在实例文件中。 |
| `--observer-token T` | 只读观察者密钥（不能与 `--token` 相同）。也可通过环境变量 `REF_OBSERVER_TOKEN` 给出。默认随机生成 32 位十六进制字符串并写入实例文件（`observer_token`），供本地 `ref-web` 自动发现。 |
| `--log FILE` | 日志文件。默认：`~/.local/state/ref/logs/server-<pid>.log`。 |
| `--status [--json]` | 列出运行中的后端及其端口、地址、目录和设置。没有运行中的后端时退出码为 1。 |
| `--stop [PID]` | 停止所有运行中的后端，或停止指定 PID 的后端。 |
| `-V`, `--version`, `-h`, `--help` | 版本和帮助。 |

`ref-server --stop` 和 `--status` 支持跨协议版本工作。如果界面客户端与 `ref-server` 的协议版本不一致，`ref-server` 会拒绝连接，并提示你更新客户端，或先运行 `ref-server --stop` 再重新启动。

## 在另一台机器上运行后端

```bash
# 在服务器上
ref-server --port 7777 --allow-host 192.168.1.20 --token "$(openssl rand -hex 16)" --idle-timeout -1

# 在你的机器上
ref --server ws://server:7777 --token <同一个令牌>
```

```bash
# 只读观察者连接（TUI、GUI 或 WebUI）
ref --server ws://server:7777 --token <observer-token>
ref-gui --server ws://server:7777 --token <observer-token>
ref-web --server ws://server:7777 --observer-token <observer-token> --observer-key <observer-key>
```
传入后端的观察者令牌（或在 `ref-web` 中使用 `--observer-key` 登录）即进入只读观察者模式，界面锁定为实时会话视图，不提供写操作也不保持后端保活。

该连接为不带 TLS 的普通 WebSocket，任何持有令牌的人都能控制后端，而后端可以在那台机器上运行命令。请只允许你信任的主机，或者通过 SSH 隧道连接并保留默认的仅回环设置：

```bash
ssh -L 7777:127.0.0.1:7777 server
ref --server ws://127.0.0.1:7777 --token <token>
```

## 文件与目录

| 路径 | 内容 |
|---|---|
| `~/.config/ref/`, `~/.config/opencode/` | 全局配置和旧版 `ref.json.<n>.bak` 方案。`profiles.json`、`subscriptions-state.json`、受管方案和恢复文件可能包含凭据和完整配置，请妥善保密。参见[订阅与迁移](configuration.zh-CN.md#远程订阅)。 |
| `~/.local/share/ref/sessions/` | 旧版 JSON 会话的导入目录。 |
| `~/.local/share/ref/ref.db` | SQLite 会话数据库。升级到 v6 后，旧图仍内联在消息中，用户随提示新上传的图片则以引用保存。 |
| `~/.local/share/ref/attachments/` | 新上传的提示图片，按后端收到的原始字节保存。 |
| `~/.local/state/ref/instances/<pid>.json` | 每个运行中的后端一个文件：端口、令牌、`observer_token` 和设置。只有你自己可读（权限 600）。 |
| `~/.local/state/ref/prompt-history.jsonl` | 提示历史（500 条），`ref` 和 `ref-gui` 共用。 |
| `~/.local/state/ref/tui.json` | `ref` 的偏好设置（保存的默认 `backendUrl` 与 `backendToken`）。Unix 下仅本人可读（权限 600）。 |
| `~/.local/state/ref/gui.json` | `ref-gui` 的设置（[设置](gui.zh-CN.md#设置)）。 |
| `~/.local/state/ref/web/login-token` | `ref-web` 的登录 token，即默认密钥，仅你本人可读（权限 600）。在 `ref-web` 停止时删除它即可换新 token。 |
| `~/.local/state/ref/web/observer-token` | `ref-web` 的只读观察者 token，即默认 `--observer-key`（除使用 `--server` 且未传 `--observer-token` 外自动创建），仅你本人可读（权限 600）。在 `ref-web` 停止时删除它即可换新 token。 |
| `~/.local/state/ref/web/salt` | 密钥的 salt（16 个随机字节的十六进制，非秘密；权限 600）。浏览器保存由密钥和 salt 推导出的值；换了 salt 后，浏览器会重新询问密钥。 |
| `~/.local/state/ref/web/port` | `ref-web` 上次使用的端口；未指定 `--port` 时先试它。 |
| `~/.local/state/ref/web/instances/<pid>.json` | 每个运行中的 `ref-web` 一个文件：端口、host、tls、版本、启动时间。不含密钥，权限 600。 |
| `~/.local/state/ref/web/tls/` | 自签名 TLS 证书（`cert.pem`、`meta.json`）与私钥（`key.pem`，权限 600；目录权限 700），在非回环 `--host` 启用 HTTPS 时创建。 |
| `~/.local/state/ref/logs/` | 后端日志，包括配置警告。 |
| `<tmp>/ref-tool-output/`、`<tmp>/ref-mock-*`、`<tmp>/ref-zsh-comp-*` | 系统临时目录下的临时文件：`bash`、`webfetch` 超长输出截断后的完整落盘目录（`<tmp>/ref-tool-output/`），以及临时 mock/补全工作目录。 |

在 Windows 上，`~` 指 `%USERPROFILE%`。上述权限（文件 600，目录 700）只在 Unix 上生效；在 Windows 上，这些文件依靠用户配置文件目录的访问权限。

**备份与回退。** 请使用后端实际的数据目录：优先使用 `$REF_DATA_DIR`，其次是 `$XDG_DATA_HOME/ref`，默认是 `~/.local/share/ref`。

- **升级前**，停止所有后端和其他写入进程。为 `ref.db`、已有的旧会话目录、配置目录和外部方案创建同一时点的一致快照。如有 `ref.db-wal`，请一并备份，其中可能有已提交但尚未写回 `ref.db` 的更改。
- **升级后**，每次备份仍须停写，并将数据库与整个 `attachments/` 目录成套备份，包括 `.store-id` 等隐藏元数据。不要单独删除附件对象，多条消息可能共用同一对象。
- **回退时**，先停写并恢复完整的升级前快照，再启动旧后端。仅替换程序不够。

## 环境变量

| 变量 | 含义 |
|---|---|
| `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `DEEPSEEK_API_KEY`, `OPENROUTER_API_KEY` | 添加对应的内置提供商（参见[快速开始](configuration.zh-CN.md#快速开始)）。 |
| `OPENCODE_CONFIG`, `REF_CONFIG` | 额外加载的配置文件。 |
| `OPENCODE_CONFIG_DIR` | 用该目录替代 `~/.config/opencode`。 |
| `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` | 分别替代 `~/.config`、`~/.local/share` 和 `~/.local/state`。 |
| `REF_DATA_DIR`, `REF_STATE_DIR` | 直接替代数据目录和状态目录（`…/share/ref` 和 `…/state/ref`）。 |
| `REF_WEB_KEY` | `ref-web` 的 `--key`：浏览器登录用的密钥（至少 16 个字符）。 |
| `REF_OBSERVER_TOKEN` | `ref-server` 的 `--observer-token`：只读观察者密钥（不能与 `--token` 相同）。 |
| `REF_WEB_OBSERVER_KEY` | `ref-web` 的 `--observer-key`：浏览器只读观察者登录密钥（至少 16 个字符）。 |
| `REF_WEB_OBSERVER_TOKEN` | `ref-web` 的 `--observer-token`：`--server` 所指后端的只读观察者令牌。 |
| `REF_LOG` | 后端日志过滤器，使用 `tracing` 语法（默认 `info`；例如 `debug` 或 `ref_llm=trace`）。 |
| `REF_DUMP_REQUESTS=DIR` | 把每个 LLM 请求体写入 `DIR`（包含 API 密钥的请求头永远不会写入）。 |
| `REF_TUI_LOG=FILE` | 把 TUI 的输入调试日志写入 `FILE`。 |
| `GITHUB_TOKEN`, `GH_TOKEN` | `webfetch` 请求 GitHub API 时使用。 |
| `HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY` | 对外 HTTP 请求的代理：LLM API、`webfetch` 和远程 MCP 服务器。 |
| `VISUAL`, `EDITOR` | `ctrl+x e` 使用的编辑器（默认 `vi`，Windows 上为 `notepad`）。 |
