<div align="center">

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/app/ref-lockup-dark.svg">
    <img src="assets/app/ref-lockup-light.svg" alt="ref" height="96">
  </picture>
</h1>

**配备纯 Rust 后端与终端前端（`ref-server`、`ref`）、原生 Qt 桌面 GUI（`ref-gui`）及轻量网页前端（`ref-web`）的编程智能体框架。**

会话运行在具备 SQLite 持久化能力的 `ref-server` 后端中，与负责展示的前端彻底分离。
多个会话可并行工作、通过跨会话原语协同通信，并持续驻留以支持在终端（TUI）、桌面（GUI）与网页（WebUI）之间随时查看与无缝接力。

[![CI](https://github.com/GDNDZZK/ref/actions/workflows/ci.yml/badge.svg)](https://github.com/GDNDZZK/ref/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/GDNDZZK/ref?sort=semver)](https://github.com/GDNDZZK/ref/releases/latest)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue.svg)](LICENSE)
![Platforms](https://img.shields.io/badge/platform-Linux%20%7C%20macOS%20%7C%20Windows-lightgrey)

[English](README.md) · **简体中文**

<br>

<img src="docs/images/gui-split-view-zh.png" alt="ref-gui 并排显示四个后台会话" width="720">

<sub>桌面 GUI 分屏视图中同时运行的四个会话。</sub>

</div>

---

## 特性

- **纯 Rust 后端与终端（`ref-server`、`ref`、`ref-web`）。** 不同于依赖 Node/Bun 运行时的同类框架，`ref-server`、`ref` 与 `ref-web` 均为原生 Rust 二进制程序，零运行时依赖、冷启动快、常驻内存低，并通过增量 SQLite 持久化（`ref.db`）长时间稳定托管大量并发会话。
- **原生 Qt 桌面 GUI（`ref-gui`），而非 Electron 套壳。** `ref-gui` 直接基于 Qt 6 / Qt Quick 原生渲染，不内嵌浏览器外壳，在高并发分屏视图下依然流畅跟手，并提供原生两态置顶悬浮球与系统通知。
- **轻量网页前端（`ref-web`）。** 单一 Rust 二进制内置轻量 Vue 3 WebUI，无需额外部署前端服务，支持可选 HTTPS 与 XChaCha20-Poly1305 信道加密，便于手机、平板、跨设备与局域网访问。
- **彻底的前后端分离。** `ref-server` 后端负责运行会话、智能体循环、LLM 调用、工具与权限；终端（TUI）、桌面（GUI）与网页（WebUI）三个独立前端共用同一后端，支持交互式热切换本地或远程后端（可临时切换或设为默认）、多前端同时打开同一会话无缝接力，以及只读**观察者模式**（`--observer-token` / `--observer-key`）——将三端锁定为仅限实时会话的分屏监控视图。
- **原生多会话编排与分屏监控。** 子会话拥有独立身份（唯一 Peer 名称、创建者与根任务归属）及后端跨会话协作原语（`create_session`、`send_message`、`message_status`、`read_session`、`resume_session`、`close_session`、`list_sessions`）。分屏视图实时平铺全部后台会话，支持同源根任务色标、按直接父会话筛选、二次点击取消聚焦以及选中卡片随时人工接管。
- **会话暂存组（Stash）。** 可将当前一批并行运行的会话打包命名一键暂存，瞬间清空活跃工作区以切换其他任务；后续随时按组完整恢复所有成员会话，无缝继续推进。
- **面向大型仓库与超长会话的工程细节。** Hashline 锚定编辑（`[path#TAG]`）会在文件视图过期时校验或重映射行号，避免写坏文件；细粒度工具权限（按命令、路径与 URL 模式配置允许/询问/拒绝）结合编辑预览 diff 与执行前可取消倒计时，兼顾效率与安全；依托 SQLite 区间按需加载与连续消息滑动窗口（默认 50 条），上万条消息的超长会话也能秒开并流畅浏览；此外，ref 还支持 Mermaid 图表、LaTeX 数学公式与 CJK 友好 Markdown 渲染，并内置右侧零请求拖拽预览滑块、`N / 总数` 快捷跳转、自动上下文压缩、限流与服务中断无限重试，以及跨提供商图片自动缩放。
- **多模型中立、可视化配置与 MCP。** 原生支持 Anthropic Messages、OpenAI Responses 及任意兼容 OpenAI 的 Chat Completions 端点（支持按智能体与 `small_model` 独立配置推理变体；无原生 Gemini 或 Bedrock 客户端），支持 stdio 与 Streamable HTTP 的 MCP 服务器，内置支持热重载的图形化 `ref.json` 多方案配置编辑器与完整中英双语前端。
- **支持 Linux、macOS 与 Windows**（x86_64 与 arm64）。

## 前端

三种前端展示的是同一后端里的会话，同一个会话可以同时在多个前端中打开。

<div align="center">

<img src="docs/images/gui-permission-card-zh.png" alt="ref-gui：一次编辑正在等待授权" width="720">

<sub><b>桌面 GUI</b>（<code>ref-gui</code>）。工具正在等待授权：允许（<code>Ctrl+Enter</code> / <code>Cmd+Enter</code>）、本会话内允许（<code>Ctrl+Shift+Enter</code> / <code>Cmd+Shift+Enter</code>）或拒绝（<code>Esc</code>）。</sub>

<img src="docs/images/web-split-view-zh.png" alt="ref-web：网页（WebUI）中的分屏视图" width="720">

<sub><b>网页（WebUI）</b>（<code>ref-web</code>）。一致的交互布局，此处展示分屏视图。</sub>

<img src="docs/images/tui-main.png" alt="终端中的 ref" width="960">

<sub><b>终端（TUI）</b>（<code>ref</code>）。工具调用、回复与输入框；侧边栏显示当前会话、待办清单与运行中的会话。</sub>

</div>

## 安装

### 下载

先选择前端，再从[最新发布版](https://github.com/GDNDZZK/ref/releases/latest)下载对应系统的压缩包。每个压缩包均包含对应前端、`ref-server`（后端）、中英文 README、许可证和 `docs/`。

| 前端 | 压缩包 | 内容 |
|---|---|---|
| 终端（TUI） | `ref-tui-<version>-<platform>` | `ref`、`ref-server` |
| 桌面（GUI） | `ref-gui-<version>-<platform>` | `ref-gui`（macOS 上为 `ref.app`）、所需依赖库、`ref-server` |
| 网页（WebUI） | `ref-web-<version>-<platform>` | `ref-web`、`ref-server` |
| 全部 | `ref-all-<version>-<platform>` | `ref`、`ref-gui`、`ref-web`、`ref-server` |

| 系统 | `<platform>` 与文件类型 |
|---|---|
| Linux x86_64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `aarch64-unknown-linux-gnu.tar.gz` |
| macOS Apple 芯片 | `aarch64-apple-darwin.tar.gz` |
| macOS Intel | `x86_64-apple-darwin.tar.gz` |
| Windows x86_64 | `x86_64-pc-windows-msvc.zip` |
| Windows arm64 | `aarch64-pc-windows-msvc.zip` |

例如 `ref-tui-v0.3.0-x86_64-unknown-linux-gnu.tar.gz`。解压后，请将程序放到 `PATH` 中的**同一个目录**下；每个前端都会在自身所在目录中查找 `ref-server`：

```bash
tar -xzf ref-tui-*.tar.gz
install -m 755 ref-tui-*/ref ref-tui-*/ref-server ~/.local/bin/
```

GUI 压缩包解压后是一个必须保持完整的目录：`ref-gui` 会在自身所在目录中查找依赖库、插件和 `ref-server`。请将整个目录解压到希望长期存放的位置，并从该处运行 `ref-gui`。

所有前端共用同一个后端。如果安装了多个前端，其中任何一个都会自动连接到已在运行的后端。

- **Linux**：`ref`、`ref-web` 和 `ref-server` 需要 glibc 2.35 或更高版本（Ubuntu 22.04、Debian 12、Fedora 36、RHEL 10、Arch 及更新版本）。NixOS 需开启 `programs.nix-ld.enable = true`。
- **Linux 上的 GUI**：需要 glibc 2.38 与 GCC 13 的 C++ 运行库（带 `CXXABI_1.3.14` 的 `libstdc++`），即 Ubuntu 24.04、Debian 13、Fedora 39、Arch 及更新版本。它在 Ubuntu 22.04 和 Debian 12 上无法启动（`ref-all` 压缩包中仅 GUI 受影响）。当设置了 `WAYLAND_DISPLAY` 时，它会原生运行在 Wayland 上，否则回退到 X11（或 XWayland）。运行还需要以下系统库（多数桌面环境已预装，下为 Debian 与 Ubuntu 包名）：`libwayland-client0`、`libwayland-cursor0`、`libwayland-egl1`、`libxcb-cursor0`、`libxkbcommon-x11-0`、`libxcb-icccm4`、`libxcb-image0`、`libxcb-keysyms1`、`libxcb-randr0`、`libxcb-render-util0`、`libxcb-shape0`、`libxcb-xkb1`、`libegl1`、`libfontconfig1` 和 `libdbus-1-3`。如需将 `ref` 添加到应用菜单（Wayland 下需要借此显示窗口图标），请复制 desktop 文件与图标，并将程序链接到 `PATH`：

  ```bash
  install -Dm644 ref-gui.desktop ~/.local/share/applications/ref-gui.desktop
  install -Dm644 ref.svg ~/.local/share/icons/hicolor/scalable/apps/ref.svg
  ln -s "$PWD/ref-gui" ~/.local/bin/ref-gui
  ```
- **macOS**：程序未使用开发者证书签名（`ref.app` 带有 ad-hoc 签名）。如果被 macOS 拦截，请运行 `xattr -dr com.apple.quarantine ref ref-web ref-server ref.app`（按压缩包中实际包含的文件名调整）。`ref.app` 可移至 `/Applications`。

每个发布版均附带 `SHA256SUMS` 文件，用于校验下载内容。

#### Windows

**Windows 目前仅发布便携 ZIP。** 解压前，请核对 ZIP 的 SHA-256 是否与同一发布版 `SHA256SUMS` 中**同名文件**的记录一致。校验和不等于签名：ref 未签名，Windows 可能提示未知发布者。

**便携 ZIP**：解压到独立目录，直接运行前端（如 `ref-gui.exe`；已附带 Visual C++ 运行库）。`bash` 工具依赖 [Git for Windows](https://git-scm.com/download/win) 提供的 Git Bash。便携版按原包型（TUI、GUI、Web 或 all）用 ZIP 更新，可能替换整个子目录，请把个人文件放在目录外。

**Setup（尚未发布，仅限首装）**：计划中的完整 `ref-all` 安装器仍需在两种架构上验证。若今后的[发布版](https://github.com/GDNDZZK/ref/releases)附有安装器，请选择匹配架构的 EXE，运行前对照该版 `SHA256SUMS` 中**同名 EXE** 的记录核对 SHA-256：

- x64：`ref-setup-<version>-x86_64-pc-windows-msvc.exe`
- ARM64：`ref-setup-<version>-aarch64-pc-windows-msvc.exe`

以当前用户运行，不要提权。只选一个本地 NTFS 分区上的父目录作为安装根目录（默认 `%LOCALAPPDATA%\Programs`）。父目录可非空，待安装的子目录必须为空或不存在。

- **ref** 固定装入 `<根>\ref`。展开「自定义安装」可更改默认选项：将 `<根>\ref\.ref-setup\bin` 加入用户 `PATH`、创建桌面和开始菜单快捷方式。
- **Git**：已有可用的 Git 和 Git Bash 时静默复用。否则另显示两项，均默认勾选：将 PortableGit 装入 `<根>\git`，将 `<根>\git\cmd` 加入用户 `PATH`。离线安装请取消勾选 PortableGit。安装器按内置 SHA-256 校验官方下载包。准备阶段失败可重试、仅安装 ref 或取消。没有 Git Bash 时，`bash` 工具可能不可用。

`PATH` 变化后请完全退出并重开终端或 IDE。待工作结束后正常退出旧 `ref-server`，避免再次连接到旧后端。

<details>
<summary>静默安装</summary>

请替换为实际下载的文件名：

```text
ref-setup-<version>-<target>.exe /VERYSILENT /SP- /SUPPRESSMSGBOXES /NORESTART /ROOT="D:\Programs" /REFPATH=yes
```

位置仅用 `/ROOT` 指定，不用 `/DIR` 或 `/LOADINF`。`/REFPATH`、`/PORTABLEGIT`、`/GITPATH` 取 `yes` 或 `no`，均默认 `no`。`/GITPATH=yes` 必须配合 `/PORTABLEGIT=yes`。

</details>

**安装器退出码**：仅 `0` 表示成功。`20` 表示 ref 已安装，但 PortableGit 安装、`PATH` 设置或快捷方式创建未完成或未能核实。手动添加路径前请先核查用户 `PATH`。`21` 表示安装不完整，请勿启动 ref，先核查再卸载。

**安装版更新与卸载**

- **在应用内更新**，不要重跑安装器。ref 校验同架构的兼容包 `ref-all-<tag>-<target>.zip`，将包版本同步到 Windows「已安装的应用」，不改安装位置、`PATH` 或快捷方式。
- **入口登记未完成**：安装器完成 `PATH` 和快捷方式登记前无法更新。若 ref 的 `PATH` 变更仍未决，也无法卸载。请人工核查安装记录和用户 `PATH`；`recover` 不会处理这项未决变更。
- **文件冲突**：更新保留无关文件。受管文件被修改或替换、仍需的文件缺失、新增路径已被占用（即使内容相同）都会阻止更新。请备份改动，将冲突的个人文件移出后重试；若安装已损坏，请先安全卸载再重装。
- **更新中断**：退出 ref 及其后端，以同一用户在 `<根>\ref` 中运行 `.\.ref-setup\ref-maint.exe recover`。此离线命令回滚未提交的更新，完成已提交更新的收尾。成功后重新打开 ref。若核验失败，请保留现场和备份供核查。
- **卸载**：从「已安装的应用」卸载。安装器移除自有管理组件、经核实未变的当前包文件和原始快捷方式，且仅撤回它新增的 ref `PATH` 项。修改过或重建的文件、无关文件、父目录、配置、会话和密钥均保留。若文件被占用，请关闭 ref 后通过 Windows 重试。若核验失败或卸载收尾中断，请保留现场供核查。
- **残留快捷方式**：若首装在创建快捷方式后、登记前中断，卸载不会删除未登记的快捷方式。即使没有提示，也请检查桌面和开始菜单。维护报告不统计未登记的快捷方式，因此 `kept=0` 也不能排除这类残留。

**更新、恢复和卸载均不改动 Git 及其 `PATH` 项**，即使它们由首装添加。

**安装器第三方声明**：安装器使用 [Inno Setup 7.1.1](https://jrsoftware.org/)（© 1997–2026 Jordan Russell；部分版权 © 2000–2026 Martijn Laan）和 [RemObjects Pascal Script](https://www.remobjects.com/ps)（© 2000–2014 Carlo Kok 和 RemObjects Software, LLC）。Inno 的 `basic` 解压模式使用 Igor Pavlov 的 [LZMA SDK](https://www.7-zip.org/sdk.html) 中的公共领域 7z ANSI-C 解码器。

安装器不捆绑 PortableGit，仅在选装时直接从 [Git for Windows 官方发布页（含源码）](https://github.com/git-for-windows/git/releases/tag/v2.56.1.windows.2)下载。Git 及随附组件保留[各自的许可](https://gitforwindows.org/FAQ#licenses)。

### 从源码构建

```bash
git clone https://github.com/GDNDZZK/ref.git
cd ref
(cd web && pnpm install && pnpm build)   # 需要 Node 24 和 pnpm；ref-web 会嵌入构建结果
cargo build --release                    # 需要当前稳定版 Rust 和 C 编译器
./target/release/ref
```

GUI 使用 CMake 和 Qt 单独构建，参见[开发](docs/development.zh-CN.md#gui)。

## 快速开始

1. 设置 API 密钥，例如 `export ANTHROPIC_API_KEY=...`；也支持 `OPENAI_API_KEY`、`DEEPSEEK_API_KEY` 和 `OPENROUTER_API_KEY`。其他提供商请参阅[配置](docs/configuration.zh-CN.md#提供商与模型)。
2. 在项目目录中运行 `ref`。
3. 输入任务并按 `enter`。

若使用桌面前端，可在项目目录中运行 `ref-gui`（见[桌面 GUI](docs/gui.zh-CN.md)）；若使用网页前端，运行 `ref-web`（见[网页（WebUI）](docs/web.zh-CN.md)）即可打开页面。

终端（TUI）的常用快捷键：

| 按键 | 作用 |
|---|---|
| `ctrl+x m` / `ctrl+x a` | 选择模型 / 智能体 |
| `tab` | 切换到下一个智能体（`build` 可编辑，`plan` 规划且仅可写 `.md`） |
| `ctrl+x l` | 会话列表（运行中与历史会话） |
| `ctrl+x w` | 后台会话分屏视图 |
| `esc esc` | 中断 |
| `ctrl+x h` | 全部快捷键与命令 |

## 文档

| 文档 | 内容 |
|---|---|
| [使用 ref](docs/usage.zh-CN.md) | 会话、终端前端、提示输入、快捷键、斜杠命令、分屏视图、暂存组与多会话协作 |
| [配置](docs/configuration.zh-CN.md) | 图形化编辑器、多方案与热重载；全部配置项：提供商与模型、智能体、权限、延迟、上下文压缩、MCP、命令、指令与技能 |
| [工具](docs/tools.zh-CN.md) | 模型能做什么：文件工具、bash、webfetch、图片处理、上下文与跨会话工具 |
| [桌面 GUI](docs/gui.zh-CN.md) | `ref-gui`：安装、启动、窗口、分屏视图、对话、快捷键、设置、通知 |
| [网页（WebUI）](docs/web.zh-CN.md) | `ref-web`：启动、登录、向局域网开放、使用页面、快捷键、通知、开发页面 |
| [开发](docs/development.zh-CN.md) | 构建、测试、crate 结构、CI 与发布 |

## 致谢

- TUI 参考了 [anomalyco/opencode](https://github.com/anomalyco/opencode)。
- 部分工具参考了 [anomalyco/opencode](https://github.com/anomalyco/opencode) 和 [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi)。
- GUI 改编自 LightBlueCube/qutie 的早期版本。

## 许可证

[GPL-3.0](LICENSE)
