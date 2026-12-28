[English](tools.md) · **简体中文**

# 工具

以下是模型可以调用的工具。所有工具（包括 MCP 工具）均带有一个 `purpose` 参数：一句简短的用途说明，界面会在折叠的工具调用上显示它，让你无需逐个展开即可了解模型正在做什么。

工具错误会作为结果返回给模型，不会结束会话的当前轮次。

- [文件工具](#文件工具)
- [bash](#bash)
- [webfetch](#webfetch)
- [图片](#图片)
- [上下文工具](#上下文工具)
- [配置工具](#配置工具)
- [question](#question)
- [跨会话工具](#跨会话工具)
- [MCP 工具](#mcp-工具)

## 文件工具

| 工具 | 作用 |
|---|---|
| `read` | 读取文本文件、列出目录或返回图片。默认每页 500 行（`limit` 最大 3000，约 60 KB）。可通过 `offset` / `limit` 或 `file.rs:50-80`、`file.rs:50+10` 等路径后缀选择范围。超过 1000 字符的行会被截断。拒绝读取二进制文件。读取子目录文件时，会自动加载路径上当前上下文周期内尚未载入的 `AGENTS.md` / `CLAUDE.md`（按周期去重并受字节预算限制；压缩或撤销后重置）。 |
| `grep` | 在文件或目录树中进行正则搜索（Rust 语法），支持上下文行数和 `glob` 过滤。遵守 `.gitignore`，包含隐藏文件，跳过 `.git`、二进制文件和超过 4 MB 的文件。默认最多返回 200 条匹配（上限 2000）。 |
| `find` | 按 glob 查找文件和目录，按最新修改时间排序。遵守 `.gitignore`。默认最多返回 500 条结果。 |
| `edit` | 按行号修改已有文件（见下文）。 |
| `write` | 创建文件或完全替换文件内容，会自动创建父目录。已有文件会保留原来的换行符和 BOM。 |
| `delete` | 删除文件、符号链接或目录（需指定 `recursive`）。拒绝删除工作目录本身、`/` 和主目录。 |

路径均相对于会话目录。对于会话目录内的路径，ref 在所有平台上都统一以相对路径和 `/` 分隔符显示。

### 行锚点

文件工具使用带哈希标签的行号，参考了 [oh-my-pi](https://github.com/can1357/oh-my-pi) 的做法：

```
[src/main.rs#3F2A]
1:fn main() {
2:    println!("hi");
3:}
```

`read` 和 `grep` 先输出 `[path#TAG]` 标题行（`TAG` 为整个文件的哈希），随后输出 `N:content` 行。`edit` 接收该标签以及对应版本文件中的行号，并一次性应用全部修改（替换、删除、前插或后插），因此同一次调用中靠前的修改不会使后续行号偏移。

如果文件在标签发出后发生了变更，ref 会尽量通过 diff 把行号重映射到当前文件上（匹配 `file_hash` 时容忍行尾空格与制表符差异），并在工具卡片的 diff 下方提示行号已重映射；无法映射时则拒绝编辑并返回请求行附近的当前内容，使模型无需重新读取整个文件即可重试。

## bash

在会话目录中用 `bash -c` 运行命令，stdout 和 stderr 按顺序合并输出。

- 超时：默认 120 秒，最长 3600 秒（`0` 表示不限时）。超时后终止整个进程组：Linux 和 macOS 上先发 SIGTERM，2 秒后发 SIGKILL；Windows 上使用 `taskkill /T /F`。
- 超过 50 KB 或 2000 行的输出会从中间截断，完整输出保存到一个文件中供模型使用 `read` 读取。
- 命令运行时，输出会实时显示在界面中。
- 命令在 `TERM=dumb`、`NO_COLOR=1` 和 `PAGER=cat` 环境下运行，避免工具等待分页器或输出颜色代码。
- **必须有 bash。** Windows 上请安装 [Git for Windows](https://git-scm.com/download/win)：ref 通过 `PATH` 中的 `git.exe` 或默认安装路径找到其中的 Git Bash。`System32` 中的 WSL `bash.exe` 会被跳过，因为它在 Linux 虚拟机中运行命令，路径体系不同。macOS 上系统自带的 `/bin/bash`（3.2）可以使用；如果 `PATH` 中更靠前的位置有更新版本的 bash，则会优先使用后者。

## webfetch

获取 `http(s)` URL 的内容。

- **HTML** 默认转换为 Markdown（也可以转为纯文本或保留 HTML）。对于文章页面，除非设置 `full_page`，否则只保留正文；发生正文提取时，结果头会予以注明。
- **Markdown**：若网站通过内容协商或 `<link rel="alternate" type="text/markdown">` 提供 Markdown，则直接使用。
- **JSON** 会格式化输出；**RSS 和 Atom 订阅源**转换为条目列表；5 MB 以内的**图片**作为图片返回（参见[图片](#图片)）。
- **GitHub**：文件页面返回原始文件，issue 和 pull request 通过 API 返回讨论内容。设置了 `GITHUB_TOKEN` 或 `GH_TOKEN` 时会自动使用。
- 其他二进制内容（包括 PDF）不直接显示，会提示模型改用 `curl` 下载。
- 字符集来自 HTTP 响应头、页面本身或自动检测。
- 超过 50 KB 或 2000 行的内容会被截断，完整文本保存到文件中供 `read` 读取。
- 会使用 `HTTP_PROXY`、`HTTPS_PROXY` 和 `NO_PROXY`，但本地和私有地址始终直接连接。

## 图片

当 `images.auto_resize` 开启（默认开启）时，来自 `read`（最大 10 MB）、`webfetch` 以及附加到提示中的图片会按 oh-my-pi 的方式自动缩放。MCP 返回的图片保持原样。

- 最长边缩放到 1568 px 以内，这也是 Claude 自己会缩放到的尺寸。短边小于 200 px 的图片会被放大。
- 在 PNG 和 JPEG（质量 80）之间保留较小的那个。如果结果仍超过目标大小（500 KB，`webfetch` 为 300 KB），则先将 JPEG 质量降到 40，再超出就把图片缩小到四分之一。带透明通道的图片保持 PNG。
- 尺寸在范围内的小图片（小于目标大小的四分之一）原样发送。
- 尺寸发生变化时，工具结果会告诉模型原始尺寸，以及将坐标换算回原图的缩放比例。
- `read` 会拒绝无法解码的图片，因为提供商会拒绝整次请求。

无论该设置如何，发往 Claude 模型的请求（Anthropic API，或其他 API 上 id 中包含 `claude` 的模型）都会按 Claude 的限制检查：单边超过 8000 px 或 base64 超过 10 MB 的图片会被缩小；当一个请求中的图片超过 20 张时，所有图片都限制在 2000 px 以内。上述处理仅作用于发出的请求本身，会话仍保留原图，且结果会被缓存，重复请求无需重新编码。

当提供商拒绝请求并在错误信息中给出更严格的图片限制时（例如 Bedrock 的 `image exceeds 5 MB maximum: … > 5242880 bytes`，或 `image dimensions exceed max allowed size: N pixels`），ref 会为该提供商记住这个限制直到后端重启，并按此限制调整图片后重新发送请求。这对所有提供商都有效。若图片错误中没有可识别的限制，则按普通不可重试错误处理。

## 上下文工具

- `context_window`：查看当前会话或其他会话已用的 token 数、上限，以及建议压缩点和自动压缩点。
- `compact_context`：用模型自己撰写的摘要替换历史（待办清单非空时，会附带当前待办清单并标注其可能已滞后）。
- `goal`：查看或更新会话目标（`action`：`get`、`set`、`add_files`、`remove_files` 或 `clear`），可选传入 `text` 与 `files`（相对会话 `cwd` 或绝对路径的 UTF-8 文本或 PNG/JPEG/GIF/WebP 图片文件）。附加文件与图片会在每个上下文周期起始处（会话开始及压缩后）从磁盘实时读取并注入。

参见[上下文压缩](configuration.zh-CN.md#上下文压缩)。

## 配置工具

默认仅对内置的 `ref` 智能体启用（参见[权限](configuration.zh-CN.md#权限)）：

- `reload_config`：从磁盘为运行中的会话重新加载已保存的配置，同步 MCP 服务器并返回摘要和警告。不会应用编辑器草稿或拉取[订阅](configuration.zh-CN.md#远程订阅)。用户执行的 `/reload` 则会先尝试刷新活跃订阅。
- `mcp_status`：返回所有已配置 MCP 服务器的状态（`connected`、`connecting`、`failed` 或 `disabled`）、错误信息以及暴露给模型的工具名称列表。

## question

`question` 让模型向你提出一个或多个问题并等待回答（例如询问偏好、在几种做法之间做选择、需要澄清的地方）。它是 opencode 中的同名工具，多了一项功能。

- 每个问题有一个简短的 `header`、问题本身、选项列表（每个选项有标签和说明），还可以带 `multiple: true`（可多选）和 `custom: false`（不允许自由输入答案；否则会自动加一行 "Type your own answer"）。
- 选项可以标记 `default: true`，展示时会被预选：单选时光标默认停在它上面，多选时默认就是勾选的。没有超时限制，没人回答时问题会一直等下去。
- 一次调用包含 1 到 4 个问题，每题最多 8 个选项。超出限制的调用会作为错误返回给模型。
- 你的回答会作为结果返回给模型。你驳回问题时，模型会得到通知并继续；中断回合会取消问题。
- 等待回答的会话在所有窗口（包括会话列表）里都会显示为等待状态，并像权限请求一样发出 "question" 通知。

默认只有 `build`、`plan` 和 `ref` 智能体可以提问，参见[`question` 权限](configuration.zh-CN.md#权限)。

## 跨会话工具

这些工具在后端内部运行，因此会话之间的消息能可靠送达。会话名可以是任意 Unicode 文本。

- `list_sessions`：列出后端中的会话，包括名称、id、智能体、状态、前台或后台、目录、标题（单行，最长 80 个字符）和创建者。设置 `history: true` 可包含已关闭的历史会话（最新的在前）；`creator` 可按 `"user"` 或创建者会话的名称/id 过滤（在分页切片前针对全量历史匹配）；`page`（`>= 1`，默认 `1`）和 `page_size`（`1`–`100`，默认 `50`）用于分页。
- `send_message`：向另一个会话发送消息。忙碌的会话会在当前步骤结束后读取。
- `message_status`：查看已发送的消息是仍在排队、已送达还是已读。
- `read_session`：分页读取另一个会话（运行中或已关闭的历史会话）的消息，最新的在前。
- `create_session`、`resume_session`、`close_session`：仅供设置了 [`can_spawn`](configuration.zh-CN.md#智能体字段) 的智能体使用。创建的会话在后台运行。使用 `must_report` 时，如果创建的会话未发送消息便停止，它会收到提醒去汇报。`create_session` 与 `resume_session` 还支持可选的 `goal_text` 与 `goal_files` 参数（相对路径按调用方会话的 `cwd` 解析；`resume_session` 更新的目标在下一次压缩后生效）。`resume_session` 会恢复已关闭的历史会话（并可选发送一条提示）。`close_session` 拒绝关闭前台会话。

## MCP 工具

来自 [MCP 服务器](configuration.zh-CN.md#mcp-服务器)的工具以 `<server>_<tool>` 的名称提供。其结果中的文本、图片、资源和结构化内容都会传给模型。
