[English](development.md) · **简体中文**

# 开发

## 构建

需要当前稳定版 Rust 工具链（代码使用 edition 2024 与较新的语言特性）、C 编译器（内置的 SQLite 和 TLS 库需要），以及用于 Web 前端的 [Node.js](https://nodejs.org/) 24 和 [pnpm](https://pnpm.io/)。

**先构建前端。** `ref-web` 嵌入 `web/dist/` 中的文件，若 `web/dist/index.html` 不存在，其 build 脚本会报错并停止编译。所有编译整个工作区的 cargo 命令都是如此：`cargo build`、`cargo test`、`cargo clippy --workspace`。

```bash
(cd web && pnpm install && pnpm build)
cargo build --release
./target/release/ref
```

编译产物位于 `target/release/` 中：`ref`、`ref-web` 和 `ref-server`。请让每个界面程序与 `ref-server` 放在同一个目录，因为界面会优先在自身所在目录查找 `ref-server`。修改前端后请重新运行 `pnpm build`，再重新编译 `ref-web`；cargo 会检测到 `web/dist/` 的变化。

## 测试

```bash
cargo test --workspace                                         # 所有 crate（需要 web/dist，见上文）
cargo fmt --all --check                                        # 格式检查
cargo clippy --workspace --all-targets -- -D warnings          # lint
ref --mock                                                     # 用假后端运行 TUI
(cd web && pnpm check)                                         # 前端：类型检查、lint、单元测试、生成的 Theme/Motion 文件是否最新
python3 scripts/e2e.py provider/model "prompt" [cwd]           # 用真实模型做端到端测试
REF_DUMP_REQUESTS=/tmp/dump ref-server ...                     # 导出 LLM 请求体
```

`ref-web` 中需要启动后端的测试会使用与 `ref-web` 同目录的 `ref-server`，找不到时会失败并给出提示。`cargo test --workspace` 会构建它；单独运行 `cargo test -p ref-web` 时，请先运行 `cargo build -p ref-server`。

部分测试会启动 `python3`（假 MCP 服务器）和 `bash`。端到端测试脚本需要 Python 的 `websockets` 包和一个已配置的模型。

## Crate

| Crate | 内容 |
|---|---|
| `proto` | 客户端与后端之间的通信协议、共享数据类型和目录路径。 |
| `config` | 加载与合并配置（兼容 opencode）。 |
| `llm` | OpenAI Chat Completions、OpenAI Responses 和 Anthropic Messages 的流式客户端；错误分类与重试。 |
| `tools` | 内置工具：`read`、`edit`、`write`、`delete`、`grep`、`find`、`bash`、`webfetch`，以及图片缩放。 |
| `mcp` | 基于 stdio 和 Streamable HTTP 的 MCP 客户端。 |
| `sys` | 操作系统层：进程、信号、Windows 相关处理。 |
| `client` | 通过实例文件查找运行中的后端，或启动程序同目录的 `ref-server`，或启动私有的 `ref-server --mock`。由 `ref` 和 `ref-web` 共用。 |
| `server` | `ref-server`：会话、智能体循环、权限、上下文压缩、存储、跨会话消息和 WebSocket API。SQLite 模式 v6 新增 `attachment_store` 表，将数据库与 `attachments/` 绑定。保留 v5 中的 `closed_at` 列、`COALESCE(closed_at, updated_at)` 复合索引、`sessions_fts` FTS5 索引与暂存组。 |
| `tui` | `ref`：终端界面（ratatui）。 |
| `web` | `ref-web`：提供 `web/` 中的前端（嵌入并预压缩）、为浏览器完成登录，并将浏览器的 WebSocket 帧转发给 `ref-server`。见 [Web 界面](web.zh-CN.md)。 |

## 协议说明

协议类型定义在 `crates/proto` 中。由它们生成并提交到仓库的文件有两组：`crates/proto/fixtures/` 中每种帧的 JSON 样例（GUI 和 Web 前端的测试会逐个解析），以及 `web/src/proto/generated/` 中的 TypeScript 类型。生成文件过期时，`cargo test -p ref-proto` 会失败；`REF_UPDATE_FIXTURES=1 cargo test -p ref-proto` 会重写它们。`.gitattributes` 让这两个目录保持 LF 换行。

TUI、GUI 和 Web 前端均通过 WebSocket 交换 JSON 帧。收到 `Hello` 时，后端检查 `version == PROTOCOL_VERSION`（当前为 `8`），不匹配时返回 `code: "protocol_mismatch"` 并拒绝连接。唯一例外是全权限的 `ref-server-cli` 控制连接，跨版本时仅支持 `--status`（`ListSessions`）和 `--stop`（`Shutdown`）。

只有发生不兼容变更或要求统一到新基线时才递增协议版本号：

- **第 8 版**新增 `PreviewConfigReset`，可在草稿中预览重置而不写盘。保存已订阅的方案时，`SaveConfigFile` 会核对 `expected_revision` 并保留订阅。
- **第 7 版**新增远程配置订阅与外部配置路径支持（`SetConfigSubscription`、`RefreshConfigSubscription`，`CreateConfigFile` 新增可选的 `file` 与 `subscription` 字段，`ConfigFileEntry` 新增 `is_external` 与可选的 `subscription` 字段）。
- **第 6 版**新增按序号范围分页（`Messages` 的 `start_seq` / `end_seq`）、`RetryNow`、`RunToolNow`、`ResolveSessions`，以及暂存组请求（`ListGroups`、`StashAll`、`CreateGroup`、`RenameGroup`、`SetGroupLocked`、`DeleteGroup`、`AddToGroup`、`MoveGroupMember`、`RemoveFromGroup`、`MergeGroups`、`RestoreGroup`、`RestoreGroupMember`）和 `ServerFrame::GroupsChanged`、`ServerFrame::HistoryChanged`。

`SessionSnapshot` 和 `SessionEvent::Reset` 保留空的 `layout_metas` 字段以保持兼容，可选字段 `last_compaction_seq` 用于跟踪压缩边界，即使边界在已加载的窗口之外。

`ServerFrame::Response` 在 `ok: false` 时可附带机器可读的 `code` 字段（例如 `no_pending_question`、`no_pending_permission`、`not_found`、`protocol_mismatch`、`dir_not_found`、`read_only`），人类可读的 `error` 文本则保留以作兜底。使用 `observer_token` 认证的连接会在 `Hello` 中收到 `readonly: true`，不计入空闲保活且不接收全局 `Toast`/`Notify` 广播，仅可对运行中会话使用只读 RPC（`Ping`、`ListSessions`、`WatchAll`、不带目标且强制 `foreground=false` 的 `Attach`、`Detach`、`Messages`、`GetImage` 与 `GetGoalFile`；其他 RPC 返回 `read_only`）。`GetGoalFile` 只能读取成功的 `create_session` / `resume_session` 调用在 `meta.goal_files` 中记录的文件，并会复检 `read` 权限与单文件大小上限。

前端以连续窗口分页获取历史。`Attach` 返回最新消息，`Messages` 返回指定消息之前的一页或 `[start_seq, end_seq)` 序号区间，按 `limit` 截断（服务端默认 `100`、上限 `1000`，每页字节预算约 `1 MiB`）。三端默认窗口均为 `50` 条，按需加载相邻页或跳转到指定区间。

聊天消息携带图片存根（MIME 类型、大小和 `id`），不含图片字节。后端 `GetImage` RPC 经授权后按会话和图片 ID 返回图片数据。观察者不能请求 Markdown 图片预览。Web 端的 `ref-web` 将获准的 `get_image` 结果换成链接，不通过浏览器的 WebSocket 转发图片字节。浏览器通过同源 HTTP GET 获取图片字节。

历史会话列表（`Request::ListHistory`）支持可选的 `offset` 与 `exclude_live` 字段（自 `PROTOCOL_VERSION = 6` 起向后兼容；`limit` 默认 `100`、上限 `1000`），响应返回 `{ sessions, total }`，由服务端通过 SQLite `COUNT(*) + LIMIT/OFFSET`（按 `pinned_at DESC, COALESCE(closed_at, updated_at) DESC, id DESC` 排序，并在后半段偏移 `offset > total / 2` 时启用反向翻页优化）精确分页并返回匹配总数。`SessionInfo.closed_at` 独立记录关闭时间而不改动 `updated_at`（恢复时自动清除），`HistoryChange`（`Upserted` / `Deleted` / `Pinned` / `Reload`）与 `ServerFrame::HistoryChanged { change, total }` 向前端推送增量历史更新，`Request::ResolveSessions { queries }` 用于按需批量查库解析在线及持久化会话 ID 或精确名称（返回 `{ resolved: { [query]: session_id | null } }`）。

客户端使用的其他可选元数据：
- `Part::Tool.meta.warnings`：成功的 `edit` 结果中的警告字符串数组（例如行号已重映射或剥离了 `N:` 前缀）；为空时省略。
- `Part::Tool.meta.session_id` 与 `Part::Tool.meta.message_id`：跨会话工具（`send_message`、`create_session`、`resume_session`、`read_session`、`close_session`、`message_status`）附加的结构化目标会话与消息 ID，用于会话链接校验和直接跳转到目标消息。
- `PermissionRequest.preview`：内置 `edit` 和 `write` 授权请求中的可选 `EditPreview`（`{ diff, added, removed, truncated }`），在发出授权请求时通过预演计算（diff 文本上限 64 KiB、400 行，源文件上限 2 MiB；失败或超限时省略）。

## Mock 后端

`ref-server --mock` 是一个用于无 LLM 情况下开发界面的假后端。`ref-gui --mock` 和 `ref-web --mock` 会通过 `ref-client` 启动私有的 mock 后端（`ref --mock` 是另一个进程内假后端，与此无关）。

手动运行时要保持 stdin 打开，因为 stdin 读到文件末尾时它会退出：

```bash
sleep 3600 | ref-server --mock      # stdout 只打印一行 {"port":N,"token":"...","observer_token":"..."}
```

- **退出**：stdin 到达文件末尾、最后一个客户端断开，或按下 `ctrl-c`。退出时会删除临时目录。被 `SIGKILL` 杀死时会残留 `/tmp/ref-mock-*`；下一次启动 `ref-server --mock` 时会自动清理带有 `.lock` 文件且已无进程持有的残留目录（0.2.0 留下的目录没有 `.lock`，不会自动清理，可在没有 mock 运行时执行一次 `rm -rf /tmp/ref-mock-*`）。`--idle-timeout S` 改变第二个条件：`-1` 让 mock 在最后一个客户端离开后继续运行（用于演示后端比窗口存活更久，此时 stdin 必须保持打开），`S` 表示再等 `S` 秒。不带该选项时立即退出。
- **工作区**：无论客户端请求哪个目录，所有会话都在包含示例文件的临时工作区中运行（`README.md`、`NOTES.txt`、`src/parser.rs`、`src/lib.rs`、`docs/design.md`、`data/big.log`、`logo.png`、`scratch/src/parser.rs` 和 `scratch/src/lib.rs`），配置编辑也使用该临时根目录下的隔离 `config/` 目录，不会改动你的文件和 `~/.config/ref/`。工作区还预置了 3 条历史会话。
- **模型**：`mock/mock-1`（默认；200k 上下文、图片、推理、变体 `low`、`medium`、`high`）和 `mock/mock-fast`（64k）。另有一个智能体 `reviewer`。
- **权限**：`edit` 和 `write` 询问（`scratch/` 下允许）。`delete` 允许，但延迟 5 秒。`bash` 询问，以 `echo`、`ls`、`cat`、`seq`、`sleep`、`printf`、`awk` 开头的命令允许，`curl` 拒绝。`webfetch` 关闭。
- **限制**：mock 并不拦截所有操作。*导出*会写到客户端给出的路径，`!` shell 命令会真实运行，因此两者都可能写到或运行到工作区之外。脚本调用的工具只会操作工作区。目录选择器限定在工作区内，`~` 代表工作区根目录。
- **脚本**：提示词的第一个词选择脚本，不区分大小写。其他文字运行 `default`。发送 `help` 会列出全部脚本。

| 提示词 | 内容 |
|---|---|
| `help` | 列出全部脚本 |
| `hello` | 一句话回复 |
| `default` | 其他文字：回显提示词 |
| `markdown` | 标题、列表、表格、引用、链接、多种语言的代码块 |
| `reasoning` | 长推理，然后简短回答 |
| `article` | 带很多代码块的长文章（约 18 秒） |
| `slow` | 极慢的流式输出，约一分钟，用于逐帧检查 |
| `tools` | `read`、读取不存在的文件（触发出错）、`grep`、`find`、需要批准的 `edit`（带 diff）、成功的 `bash` 和以 3 退出的 `bash` |
| `stream-args` | 参数慢速流式生成的 `write` |
| `permission` | 等待批准的 `edit`：`ctrl+enter`（TUI 中亦可用 `ctrl+y`，macOS 上为 `⌘↵`）允许、`ctrl+shift+enter`（TUI 中亦可用 `ctrl+s`，macOS 上为 `⌘⇧↵`）本会话内允许、`esc` 拒绝 |
| `delay` | 带 5 秒倒计时的 `delete`（`ctrl+enter` / TUI 中 `ctrl+y` / macOS `⌘↵` 立即执行，`esc` 取消） |
| `running` | 持续输出 8 秒的 `bash` 命令 |
| `longrun` | 一条 `bash` 命令，200 秒内每 10 秒输出一行 `step N/20: tests::parser_NN ... ok`，最后回答 `All 20 tests pass.`（按 `esc` 取消）。没有窗口打开时其输出也会保留 |
| `bash-fail` | 以 1 退出的 `bash` 命令 |
| `denied` | 被配置拒绝的调用 |
| `cancel` | 永不结束的命令，用 `esc` 取消 |
| `todo` | 待办逐项勾选，大约在 5、7、9 秒，便于在多个窗口中观察状态同步 |
| `image` | 读取 `logo.png`，工具结果带图片 |
| `long` | 输出 400 行的工具，然后是长回答 |
| `retry` | 两次 529 错误（重试中），然后成功（约 6 秒） |
| `outage` | 先跑两个工具，然后同一个请求连续失败四次（529、529、连接被重置、503），等待约 2、4、8、16 秒；之后是一次 `edit`、一次 `bash` 和回答（约 30 秒） |
| `fail` | 413 上下文溢出错误，直接以错误结束本轮 |
| `fill` | 上下文接近 95%，下一条提示会先自动压缩 |
| `compact-tool` | 模型调用 `compact_context` |
| `peer` | 创建 `reviewer` 会话 `helper`，它用 `send_message` 回报 |
| `everything` | `tools`、`todo` 和 `image` 连成一个长回合 |
| `question` | 模型提出两个问题（一个单选、一个多选，都带默认值），并复述你的回答 |
| `question-one` | 一个带默认值的单选问题，`enter` 采纳默认值 |
| `stale` | 文件在 `read` 和 `edit` 之间被改动：真实的 `edit` 工具把第一次修改映射到移位后的行，拒绝第二次，模型重新 `read` 后重试 |
| `orchestrate` | 主会话先列计划，再创建 `scout`、`fixer`、`tester`、`docs` 四个助手，收齐它们的五份报告（第五份来自最后创建的 `reviewer`），最后给出总结（约 25 秒） |
| `orchestrate-long` | 和 `orchestrate` 相同，但每个助手运行一条 `bash` 命令，每 3 秒输出一次进度，持续 60 到 80 秒；总结约在 100 秒结束 |

`orchestrate` 约 25 秒，需要批准一次（`fixer` 的 `edit`）。时间线固定：助手在 1.5、3、4.5、6 秒出现，`fixer` 在 6.4 秒请求批准，主会话在 7.3 秒左右空闲，报告大约在 10.5 秒（`scout`）、12 秒（`docs`）、15.5 秒（`tester`）和 16.5 秒（`fixer`，在你于 13 秒批准之后 3.5 秒）到达。18 秒创建 `reviewer`，21 秒收到它的报告，25 秒总结结束。若提前批准，`fixer` 的报告及其后的一切都会提前，此时 `fixer` 的报告可能先于 `tester` 到达。在 `tester` 报告之前（约 15 秒前）给它发一条消息，报告就会变成 `Tests added for the parser fix. Also covered: empty input.`。主会话忙碌时到达的报告会在它的下一次请求时并入对话，计数不受影响。`orchestrate` 之后的文字不会被使用。它启动的其他脚本（`orch-scout`、`orch-fixer`、`orch-tester`、`orch-docs`、`orch-review`、`orchestrate-report`）也会出现在 `help` 里，但并非供人直接输入。

`orchestrate-long` 同样需要批准一次，约在 8 秒；若在 10 秒批准，助手大约在 66 秒（`scout`）、76 秒（`docs`）、79 秒（`tester`）和 91 秒（`fixer`）报告，`reviewer` 在 96 秒报告，100 秒总结结束。主会话从 7 秒起空闲，四个助手一直忙到各自报告为止。它可以单独运行。来自其他会话的消息，由「当前对话第一个脚本名加 `-report`」命名的脚本回答，所以 `orchestrate-long` 对应 `orchestrate-long-report`；没有此类脚本时回复 `ack`。

`stale` 和 `outage` 会改动所编辑的示例文件，且可在同一个后端内重复运行（后续修改会把名称或行改回原样）。这两个脚本操作 `scratch/src/parser.rs` 和 `scratch/src/lib.rs`（一个带 `parse_line` 函数的小 crate），因为 `scratch/` 下的编辑和 `awk` 均无需批准。`stale` 在 `read` 与 `edit` 之间用 `awk`（在 Linux、macOS、Windows 上行为一致，`sed -i` 则不然）在文件顶部插入三行注释，并改动 `scratch/src/lib.rs` 的第 12 行。`edit` 工具返回的提示（`Recovered: file changed since read; line numbers remapped.`、`Edit rejected for ... (tag #..., current #...)`）来自真实工具本身。`outage` 中的连接重置是与模拟提供商之间的套接字真的被重置，因此错误行来自 HTTP 客户端（`network error: ... Connection reset by peer`，带本机回环地址）。等待时间是引擎在 2、4、8、16 秒上下叠加最多 20% 抖动后的退避值。

## GUI

`ref-gui` 位于 `gui/` 目录（C++23、Qt Quick、CMake），与 Rust 工作区分开构建。需要支持 C++23 的编译器（GCC 13、较新的 Clang 或 Visual Studio 2022）、CMake 3.25 和 Ninja。依赖库由 `gui/scripts/` 中的两个脚本安装（CI 也会运行它们）；版本号固定在 `gui/scripts/versions.sh`（Qt 6.12.0 通过 aqtinstall 安装官方预编译包，已包含 Mermaid 与 LaTeX 数学公式渲染所需的 `Qt6::Svg` 与 `Qt6::Qml`；extra-cmake-modules、KSyntaxHighlighting、QCoro 以及 Linux 下的 `fcitx5-qt` Qt 6 输入法插件从源码编译）。启用原生 Mermaid 图表渲染时，CMake 还会嵌入 `web/node_modules/pele/dist/pele.global.js`（通过在 `web/` 中运行 `pnpm install` 获取，或通过 `-DREF_GUI_MERMAID_BUNDLE=<路径>` 指定）；传入 `-DREF_GUI_REQUIRE_MERMAID=ON`（CI 与发布构建均开启）时若缺少该文件会直接报错中止，否则回退为语法高亮源码。启用原生 LaTeX 数学公式渲染时，CMake 会通过 `web/scripts/build-gui-math.mjs` 构建并嵌入 `mathjax-svg.global.js`（需要 `node` 与在 `web/` 中运行 `pnpm install` 获取的 `mathjax-full`，或通过 `-DREF_GUI_MATH_BUNDLE=<路径>` 指定预构建包）；传入 `-DREF_GUI_REQUIRE_MATH=ON`（CI 与发布构建均开启）时若无法找到或构建该包会直接报错中止，否则回退为 LaTeX 源码：

```bash
export REF_DEPS_DIR=$HOME/ref-deps                 # 默认：gui/.deps
gui/scripts/install-qt.sh
gui/scripts/build-deps.sh
cargo build -p ref-server                          # 有两个测试针对真实后端运行
cmake -S gui -B gui/build -G Ninja \
  -DCMAKE_PREFIX_PATH="$(gui/scripts/qt-dir.sh);$REF_DEPS_DIR/prefix" \
  -DREF_SERVER=$PWD/target/debug/ref-server
cmake --build gui/build
QT_QPA_PLATFORM=offscreen QML_IMPORT_PATH=$REF_DEPS_DIR/prefix/lib/qml \
  ctest --test-dir gui/build --output-on-failure
```

配置时传入 `-DREF_GUI_BUILD_TESTS=OFF` 可跳过构建 GUI 测试套件。

**仅 Windows。** 在带 Windows SDK 的 MSVC 开发者终端中构建，确保 MSVC 的 `link.exe` 在 Git Bash 同名工具之前。安装稳定版 Rust（含 Cargo），执行 `rustup target add <target>`，目标须与 MSVC、Qt 一致：`x86_64-pc-windows-msvc` 或 `aarch64-pc-windows-msvc`。CI 传入 `-DREF_GUI_RUST_TARGET=<target>` 核对目标。使用 `-DCMAKE_BUILD_TYPE=Release`，调试时选 `RelWithDebInfo`；守卫要求发布版动态 CRT（`/MD`），不支持 `/MDd` 或 `/MT`。

即使关闭测试，`cmake --build` 也会构建并静态链接 `ref-win-install` 启动守卫。链接 GUI 无需先构建服务器；不跑后端测试时可省略上面的服务器构建命令和 `-DREF_SERVER`。首次构建较慢：Cargo 会获取锁定的依赖，在 CMake 构建树中编译。离线构建前，在仓库根目录执行 `cargo fetch --locked --target <target>` 预填同一份 Cargo 缓存，离线时设置 `CARGO_NET_OFFLINE=true`。缺少工具、库或目标不匹配时构建失败，不回退到 C++ 实现。其他平台不会为此守卫查找 Cargo。

`ref-gui` 在运行时加载 KSyntaxHighlighting 的 QML 模块。它位于 `$REF_DEPS_DIR/prefix/lib/qml`，所以从构建目录运行程序时，这个目录必须在 `QML_IMPORT_PATH` 中。部署后的包自带这个模块。

### 部署

`gui/cmake/Deploy.cmake` 包含安装规则。`cmake --install` 复制主程序，并通过 Qt 的部署 API 复制它需要的 Qt 库、插件和 QML 模块。QML 模块通过扫描 QML 源码中的 `import` 语句找到，所以新增 `import` 不需要修改任何清单。配置时加 `-DCMAKE_INSTALL_BINDIR=.`，即可得到 `ref-gui` 在顶层的平铺文件夹：

```bash
cmake -S gui -B gui/build -G Ninja -DCMAKE_INSTALL_BINDIR=. -DCMAKE_PREFIX_PATH=…
cmake --build gui/build
cmake --install gui/build --prefix stage
scripts/package.sh --version v0.2.8 --target x86_64-unknown-linux-gnu \
  --bin-dir target/release --out dist --gui-dir stage      # 需要先完成 Rust 构建，见上文
```

`cmake --install` 还会删掉 Basic 以外的 Qt Quick Controls 样式（`gui/cmake/PruneControlsStyles.cmake`）：`ref-gui` 自己设置 Basic 样式，否则对 QML import 的扫描会把五种样式都部署进去。

- **Linux**：库放在 `lib/`，程序的运行路径是 `$ORIGIN/lib`；`qt.conf` 让 Qt 到 `plugins/` 和 `qml/` 中查找。部署时显式包含 `qwayland`（及其 `wayland-*` 辅助插件）与 `libqxcb.so` 一起打包，因此设置 `WAYLAND_DISPLAY` 时 Qt 会自动使用原生 Wayland，否则回退到 `xcb`；内置的 `fcitx5-qt` 插件也让 `QT_IM_MODULE=fcitx` 在两种模式下都能工作。安装阶段还会运行 `gui/cmake/FixLinuxRpath.cmake`，通过 `patchelf` 将已部署共享库（如 `KF6::SyntaxHighlighting` 及其 QML 插件）缺失或指向构建机绝对路径的 RPATH/RUNPATH 重写为指向 `lib/` 的 `$ORIGIN` 相对路径，确保压缩包在干净机器上可自包含运行。桌面用不到的插件（QML 调试、嵌入式显示）不会部署。
- **macOS**：`macdeployqt` 生成 `ref-gui.app`。`package.sh` 把它改名为 `ref.app`，把 `ref-server` 放进 `Contents/MacOS`，再运行 `scripts/sign-macos-app.sh`：由内向外重新做 ad-hoc 签名（没有开发者证书），并用 `codesign --verify --deep --strict` 检查。`all` 压缩包里的 `ref-server` 是指向 app 内那一份的符号链接。
- **Windows**：`windeployqt` 复制 Qt DLL，CMake 把 Visual C++ 运行库放在 `ref-gui.exe` 旁边，不含软件 OpenGL 后备。程序使用 GUI 子系统（不弹控制台窗口），并带有图标和版本资源。静态守卫无需 Rust 运行时或单独的 DLL。GUI 暂存目录、`programs.tar.gz`、便携 ZIP 和 `dist` 都不应包含 `.lib`、测试探针或维护工具。分别在 x64 和 ARM64 干净构建中对照 `native-static-libs` 输出和 `gui/cmake/InstallGate.cmake`，检查链接警告、`dumpbin /imports ref-gui.exe`、程序体积、冷启动和部署后的冒烟测试。

`scripts/verify-gui-package.sh DIR` 检查解压后的 `ref-gui` 压缩包，必须在它所构建的平台上运行（CI 在打包后运行它）。它会检查：不依赖构建机环境时每个库都能找到、KSyntaxHighlighting 模块在包里、Controls 样式只有 Basic，以及 `ref-gui --smoke --mock` 能连接后端并输出 `ready`（Linux 上在 `xvfb-run` 下运行）。此外，Linux 上还会检查包对系统的要求，macOS 上检查签名以及是否引用了 app 之外的路径，Windows 上检查 `ref-gui.exe` 使用 GUI 子系统。

**Linux 的要求。** C++23 需要 GCC 13，而 Ubuntu 22.04 没有，所以 CI 在 Ubuntu 24.04 上构建 Linux 版 GUI，`ref`、`ref-web` 和 `ref-server` 则仍在 22.04 上构建。在那里构建出的程序需要 glibc 2.38：Ubuntu 24.04 的头文件会把 `strtol` 等调用换成 glibc 2.38 引入的 `__isoc23_*` 符号，aqtinstall 安装的 arm64 版 Qt 也是在 Ubuntu 24.04 上构建的，同样需要 2.38（x86-64 版 Qt 最多需要 2.34）。要针对更旧的 glibc 构建 GUI，需要另一套工具链和 Qt 构建，项目目前没有。用 GCC 13 编译的程序需要 `libstdc++` 中的 `CXXABI_1.3.14`，Ubuntu 22.04 和 Debian 12 的 GCC 12 没有它。因此，只要包里有东西需要高于 glibc 2.38、`GLIBCXX_3.4.32` 或 `CXXABI_1.3.14`，`verify-gui-package.sh` 就会失败；README 中也写了同样的版本要求。如果更新的编译器或 Qt 抬高了其中某项，请同时修改脚本开头的常量和 README。

## 持续集成与发布

`.github/workflows/` 中有三个 GitHub Actions 工作流：

- **`ci.yml`** 由 Pull Request 和分支推送触发，推送到 `release-meta` 分支除外。Linux 上运行 `cargo fmt --all --check`、将警告视为错误的 Clippy、`pnpm check`、`pnpm audit --prod` 以及启用 ASan 和 UBSan 的 GUI 测试。Rust 工作区测试、GUI 构建与测试（`ctest`）覆盖 `ubuntu-24.04`、`macos-26` 和 `windows-2025`。另有 Windows x64 Setup 任务，测试的是离线夹具，而非生产安装器。
- **`release.yml`** 仅在 `GDNDZZK/ref` 首次推送精确新标签 `v0.3.0-rc.12` 时打包 Windows x64、ARM64 首装 Setup，不回退到仅发布 ZIP。其他合法标签仅发布归档。分支手动验证：`evidence` 在两种架构上解析官方 PortableGit，`real-fixture` 加测真实装卸，`test` 构建开发版、验证安装器并生成归档校验和。手动产物不发布，也不写索引。
- **`release-meta.yml`** 由 Release 事件（`published`、`edited`、`deleted`、`prereleased`、`released`）或手动触发，独立运行。它从默认分支检出 `.github/scripts`，运行 `publish-release-meta.sh` 将元数据同步到 `release-meta` 分支，不构建软件包。 同步前也要回读核验 rc.12。

普通标签通过前置检查后，`release.yml` 构建一次 Web 前端，再针对以下六个目标并行执行 Rust 构建和 GUI 构建部署。每个目标用 `scripts/package.sh` 打包，用 `scripts/verify-gui-package.sh` 检查 GUI 压缩包。发布任务生成 `SHA256SUMS` 并新建 GitHub Release，不替换已有 Release。发布后由另一项任务同步发布元数据。

| 目标 | Runner（Linux 的 GUI 与打包） | 压缩包 |
|---|---|---|
| `x86_64-unknown-linux-gnu` | Ubuntu 22.04（24.04） | `.tar.gz` |
| `aarch64-unknown-linux-gnu` | Ubuntu 22.04 arm64（24.04 arm64） | `.tar.gz` |
| `x86_64-apple-darwin` | macOS 15 Intel | `.tar.gz` |
| `aarch64-apple-darwin` | macOS 26（`MACOSX_DEPLOYMENT_TARGET=15.0`） | `.tar.gz` |
| `x86_64-pc-windows-msvc` | Windows Server 2025 | `.zip` |
| `aarch64-pc-windows-msvc` | Windows 11 arm64 | `.zip` |

每个目标生成四个压缩包。每个压缩包里是一个同名文件夹，包含该界面、`ref-server`、两个 README、许可证和 `docs/`。

| 压缩包 | 程序 |
|---|---|
| `ref-tui-<version>-<target>` | `ref`、`ref-server` |
| `ref-gui-<version>-<target>` | GUI（见[部署](#部署)）、`ref-server` |
| `ref-web-<version>-<target>` | `ref-web`、`ref-server` |
| `ref-all-<version>-<target>` | `ref`、`ref-web`、GUI、`ref-server` |

在 `cargo build --release` 之后手动打包：

```bash
scripts/package.sh --version v0.2.8 --target x86_64-unknown-linux-gnu \
  --bin-dir target/release --out dist [--gui-dir stage]
```

未传入 `--gui-dir`（即 `cmake --install` 的结果目录，见[部署](#部署)）时不生成 `gui` 压缩包，`all` 里也没有 GUI。

**普通标签示例（不适用于 `v0.3.0-rc.12`）。** 标签的基础版本必须匹配 `Cargo.toml` 中的 `[workspace.package]` 版本。例如，`version = "0.2.8"` 时，`v0.2.8-rc.4` 是预发布标签。工作流依次查找 `.github/release-notes/v0.2.8-rc.4.md` 和 `.github/release-notes/v0.2.8.md`，均不存在时才由 GitHub 自动生成说明。

**`v0.3.0-rc.12` 的发布说明没有回退。** 必须提供专用的 `.github/release-notes/v0.3.0-rc.12.md` 普通文件（不能是符号链接），并在其中链接到该标签下的 `docs/third-party-notices.md`。双架构必须通过生产装卸、离线套件与真实 Git 夹具。只读任务校验 24 个归档和两个未签名的 Setup；发布任务复算同一份 `SHA256SUMS` 后一次预发布 27 件，不设为最新版。回读核对标志、文件名和下载摘要后才同步索引，稳定版指针不变。

标签构建时，`release.yml` 去掉标签的前导 `v` 作为展示版本号（上例为 `0.2.8-rc.4`）。Rust 编译时接收 `REF_VERSION`（`ref_proto::APP_VERSION`）；CMake 接收 `-DREF_GUI_DISPLAY_VERSION=...`，用于 `REF_GUI_VERSION` 宏、macOS 的 `CFBundleShortVersionString` 和 Windows 的 `ProductVersion`。手动 `test` 构建使用 `<cargo_version>-dev.<SHA 前 7 位>`。
