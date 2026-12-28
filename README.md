<div align="center">

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/app/ref-lockup-dark.svg">
    <img src="assets/app/ref-lockup-light.svg" alt="ref" height="96">
  </picture>
</h1>

**A coding agent harness with a pure Rust backend and terminal frontend (`ref-server`, `ref`), a native Qt desktop GUI (`ref-gui`), and a lightweight WebUI (`ref-web`).**

Sessions run inside the `ref-server` backend with SQLite persistence, completely separate from the frontends that display them.
Multiple sessions work side by side, coordinate via cross-session primitives, and stay open for seamless handoff across Terminal (TUI), Desktop (GUI), and WebUI.

[![CI](https://github.com/GDNDZZK/ref/actions/workflows/ci.yml/badge.svg)](https://github.com/GDNDZZK/ref/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/GDNDZZK/ref?sort=semver)](https://github.com/GDNDZZK/ref/releases/latest)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue.svg)](LICENSE)
![Platforms](https://img.shields.io/badge/platform-Linux%20%7C%20macOS%20%7C%20Windows-lightgrey)

**English** · [简体中文](README.zh-CN.md)

<br>

<img src="docs/images/gui-split-view.png" alt="ref-gui showing four background sessions side by side" width="720">

<sub>Four sessions at work in the split view of the desktop GUI.</sub>

</div>

---

## Features

- **Pure Rust backend & terminal (`ref-server`, `ref`, `ref-web`).** Unlike Node/Bun-based harnesses, `ref-server`, `ref`, and `ref-web` are native Rust binaries with zero runtime dependencies, fast cold starts, and low resident memory—backed by incremental SQLite persistence (`ref.db`) for hosting many concurrent sessions over long runs.
- **Native Qt desktop GUI (`ref-gui`), not Electron.** Built directly on Qt 6 / Qt Quick instead of a bundled browser shell, `ref-gui` stays responsive under high-concurrency split views and provides a native two-state always-on-top floating ball and system notifications.
- **Lightweight WebUI (`ref-web`).** A single Rust binary embeds a lightweight Vue 3 WebUI with no separate frontend server to deploy, supporting optional HTTPS and XChaCha20-Poly1305 channel sealing for phone, tablet, cross-device, and LAN access.
- **Complete backend–frontend separation.** The `ref-server` backend runs sessions, the agent loop, LLM calls, tools, and permissions; Terminal (TUI), Desktop (GUI), and WebUI are independent frontends sharing the same backend, with interactive hot-switching between local and remote backends (temporary or saved default), simultaneous multi-frontend handoff on the same session, and a read-only **Observer Mode** (`--observer-token` / `--observer-key`) that locks all three frontends into a live-only split monitoring view.
- **First-class multi-session orchestration & split monitoring.** Sub-sessions have independent identities (unique peer names, creators, and root-task tracking) and backend cross-session primitives (`create_session`, `send_message`, `message_status`, `read_session`, `resume_session`, `close_session`, `list_sessions`). Split view tiles all background sessions live with root-task color coding, direct-parent creator filtering, click-again unfocus, and instant takeover on the focused tile.
- **Session stash groups.** Pack a whole working set of concurrent live sessions under a name in one step to clear your workspace when switching contexts, and restore the entire group intact whenever you are ready to pick back up.
- **Engineered for large repositories & ultra-long sessions.** Hashline-anchored edits (`[path#TAG]`) detect or remap stale file views instead of corrupting files; per-tool permissions (`allow` / `ask` / `deny` by command, path, and URL patterns) pair with edit/write preview diffs and cancellable pre-execution countdowns; SQLite range loading plus a continuous sliding message window (default 50 messages) lets transcripts with tens of thousands of messages open instantaneously; ref also renders Mermaid diagrams, LaTeX math, and CJK-friendly Markdown, and includes a zero-request drag scrubber, `N / total` jump navigation, automatic context compaction, unlimited retries for rate limits and outages, and automatic image downscaling.
- **Open multi-provider stack, visual config & MCP.** Supports Anthropic Messages, OpenAI Responses, and any OpenAI-compatible Chat Completions endpoint (with per-agent and `small_model` reasoning variants; no native Gemini or Bedrock client), MCP servers over stdio and Streamable HTTP, a built-in visual `ref.json` multi-profile editor with hot reload, and full English / Simplified Chinese UI.
- **Linux, macOS, and Windows**, on x86_64 and arm64.

## Frontends

All three frontends show the same sessions from one backend, and a session can be open in several of them at once.

<div align="center">

<img src="docs/images/gui-permission-card.png" alt="ref-gui: an edit waits for permission" width="720">

<sub><b>Desktop GUI</b> (<code>ref-gui</code>). A tool waits for permission: allow (<code>Ctrl+Enter</code> / <code>Cmd+Enter</code>), allow for the session (<code>Ctrl+Shift+Enter</code> / <code>Cmd+Shift+Enter</code>), or deny (<code>Esc</code>).</sub>

<img src="docs/images/web-split-view.png" alt="ref-web: the split view in the WebUI" width="720">

<sub><b>WebUI</b> (<code>ref-web</code>). Consistent layout in the browser, here showing split view.</sub>

<img src="docs/images/tui-main.png" alt="ref in the terminal" width="960">

<sub><b>Terminal (TUI)</b> (<code>ref</code>). Tool calls, replies, and the input box; the sidebar shows the session, its to-do list, and live sessions.</sub>

</div>

## Installation

### Download

Pick a frontend, then get the archive for your system from the [latest release](https://github.com/GDNDZZK/ref/releases/latest). Every archive includes that frontend, `ref-server` (the backend), both READMEs, the license, and `docs/`.

| Frontend | Archive | Contents |
|---|---|---|
| Terminal (TUI) | `ref-tui-<version>-<platform>` | `ref`, `ref-server` |
| Desktop (GUI) | `ref-gui-<version>-<platform>` | `ref-gui` (on macOS `ref.app`), the libraries it needs, `ref-server` |
| WebUI | `ref-web-<version>-<platform>` | `ref-web`, `ref-server` |
| All | `ref-all-<version>-<platform>` | `ref`, `ref-gui`, `ref-web`, `ref-server` |

| System | `<platform>` and file type |
|---|---|
| Linux x86_64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `aarch64-unknown-linux-gnu.tar.gz` |
| macOS Apple silicon | `aarch64-apple-darwin.tar.gz` |
| macOS Intel | `x86_64-apple-darwin.tar.gz` |
| Windows x86_64 | `x86_64-pc-windows-msvc.zip` |
| Windows arm64 | `aarch64-pc-windows-msvc.zip` |

For example, `ref-tui-v0.3.0-x86_64-unknown-linux-gnu.tar.gz`. Unpack it and put the programs **in the same directory** on your `PATH`; each frontend looks for `ref-server` next to itself:

```bash
tar -xzf ref-tui-*.tar.gz
install -m 755 ref-tui-*/ref ref-tui-*/ref-server ~/.local/bin/
```

The GUI archives are folders that must stay intact: `ref-gui` looks for its libraries, plugins, and `ref-server` in its own folder. Unpack the folder where you want to keep it and run `ref-gui` from there.

All frontends share one backend. If you install several, any of them connects to the already running backend.

- **Linux**: `ref`, `ref-web`, and `ref-server` need glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36, RHEL 10, Arch, and newer). NixOS needs `programs.nix-ld.enable = true`.
- **Linux GUI**: requires glibc 2.38 and the C++ runtime of GCC 13 (`libstdc++` with `CXXABI_1.3.14`): Ubuntu 24.04, Debian 13, Fedora 39, Arch, and newer. It does not start on Ubuntu 22.04 or Debian 12; in the `ref-all` archive only the GUI is affected there. It runs natively on Wayland when `WAYLAND_DISPLAY` is set and falls back to X11 (or XWayland). It requires these system libraries, most of which are already installed on desktop systems: `libwayland-client0`, `libwayland-cursor0`, `libwayland-egl1`, `libxcb-cursor0`, `libxkbcommon-x11-0`, `libxcb-icccm4`, `libxcb-image0`, `libxcb-keysyms1`, `libxcb-randr0`, `libxcb-render-util0`, `libxcb-shape0`, `libxcb-xkb1`, `libegl1`, `libfontconfig1`, and `libdbus-1-3` (Debian and Ubuntu package names). To add `ref` to your application menu (required on Wayland for the window icon), copy the desktop file and the icon, and link the program into your `PATH`:

  ```bash
  install -Dm644 ref-gui.desktop ~/.local/share/applications/ref-gui.desktop
  install -Dm644 ref.svg ~/.local/share/icons/hicolor/scalable/apps/ref.svg
  ln -s "$PWD/ref-gui" ~/.local/bin/ref-gui
  ```
- **macOS**: the binaries are not signed with a developer certificate (`ref.app` has an ad-hoc signature). If macOS blocks them, run `xattr -dr com.apple.quarantine ref ref-web ref-server ref.app` (adjust the names to match your archive). `ref.app` can be moved to `/Applications`.

Each release includes a `SHA256SUMS` file for verifying downloads.

#### Windows

**Windows releases currently offer portable ZIPs only.** Before extracting a ZIP, verify its SHA-256 against the entry for that exact filename in the same release’s `SHA256SUMS`. Checksums aren’t signatures: ref is unsigned, so Windows may warn about an unknown publisher.

**Portable ZIP.** Extract to a dedicated folder and run the frontend directly (e.g. `ref-gui.exe`; the Visual C++ runtime is included). The `bash` tool uses Git Bash from [Git for Windows](https://git-scm.com/download/win). Updates use the same ZIP type (TUI, GUI, Web or all) and may replace entire subfolders. Keep personal files elsewhere.

**Setup (unreleased, first install only).** The planned `ref-all` installer still needs validation on both architectures. If a future [release](https://github.com/GDNDZZK/ref/releases) includes Setup, choose the matching EXE and verify its SHA-256 against the entry for that exact filename in the same release’s `SHA256SUMS` before running it:

- x64: `ref-setup-<version>-x86_64-pc-windows-msvc.exe`
- ARM64: `ref-setup-<version>-aarch64-pc-windows-msvc.exe`

Run as the current user without elevation. Choose one local NTFS parent folder (default `%LOCALAPPDATA%\Programs`). The parent needn’t be empty, but the target subfolders must be empty or absent.

- **ref** installs in `<root>\ref`. Expand **Customize installation** to change the defaults: add `<root>\ref\.ref-setup\bin` to your user `PATH` and create desktop and Start menu shortcuts.
- **Git:** Setup silently reuses working Git and Git Bash. Only when unavailable does it offer to install PortableGit in `<root>\git` and add `<root>\git\cmd` to your user `PATH` (separate options, both checked). Uncheck PortableGit to install offline. Setup verifies the official download against a pinned SHA-256. If preparation fails, retry, install ref alone or cancel. Without Git Bash the `bash` tool may not work.

After `PATH` changes, fully restart your terminal or IDE. Once work finishes, exit any old `ref-server` normally to avoid reconnecting to it.

<details>
<summary>Silent installation</summary>

Substitute the downloaded filename:

```text
ref-setup-<version>-<target>.exe /VERYSILENT /SP- /SUPPRESSMSGBOXES /NORESTART /ROOT="D:\Programs" /REFPATH=yes
```

Set the location with `/ROOT` only, not `/DIR` or `/LOADINF`. `/REFPATH`, `/PORTABLEGIT` and `/GITPATH` each take `yes` or `no` (default `no`). `/GITPATH=yes` requires `/PORTABLEGIT=yes`.

</details>

**Setup exit codes:** Only `0` means success. `20` means ref is installed but PortableGit, `PATH` or shortcut setup was not completed or verified. Check your user `PATH` before adding entries manually. `21` means installation is incomplete: don’t launch ref; inspect before uninstalling.

**Setup installations: updates and removal**

- **Update in the app**, not via Setup. ref verifies a compatible `ref-all-<tag>-<target>.zip` for your architecture and syncs the package version to Windows **Installed apps** without changing the location, `PATH` or shortcuts.
- **Incomplete registration:** Updates are blocked until Setup finalizes the `PATH` and shortcut records. A pending ref `PATH` change also blocks uninstall. Check the installation records and your user `PATH` manually; `recover` does not resolve this change.
- **Conflicts:** Updates preserve unrelated files but stop on changed or replaced managed files, missing required files or occupied new paths (even identical files). Back up changes and move conflicting personal files aside before retrying. For damaged installations, uninstall safely before reinstalling.
- **Interrupted update:** Close ref and its server. As the same user, run `.\.ref-setup\ref-maint.exe recover` from `<root>\ref`. This offline command rolls back uncommitted updates and finishes committed ones. Reopen ref on success. If verification fails, preserve the files and backups for inspection.
- **Uninstall** via **Installed apps**. Setup removes its own components, verified unchanged files from the current package, verified original shortcuts and only the ref `PATH` entry it added. Modified, recreated and unrelated files, the parent folder, settings, sessions and keys stay. If files are in use, close ref and retry through Windows. If verification fails or final cleanup is interrupted, preserve the remaining files for inspection.
- **Leftover shortcuts:** If Setup stops after creating a shortcut but before recording it, uninstall won’t remove it. Check the desktop and Start menu even if no warning appears. The maintenance report doesn’t count unrecorded shortcuts, so `kept=0` doesn’t rule them out.

**Updates, recovery and uninstall leave Git and its `PATH` entry untouched**, even if Setup added them.

**Setup notices.** The installer uses [Inno Setup 7.1.1](https://jrsoftware.org/) (© 1997–2026 Jordan Russell; portions © 2000–2026 Martijn Laan) and [RemObjects Pascal Script](https://www.remobjects.com/ps) (© 2000–2014 Carlo Kok and RemObjects Software, LLC). Inno’s `basic` extraction uses Igor Pavlov’s public-domain 7z ANSI-C decoder from the [LZMA SDK](https://www.7-zip.org/sdk.html).

Setup does not bundle PortableGit. If you select it, Setup downloads it directly from [Git for Windows (release and source)](https://github.com/git-for-windows/git/releases/tag/v2.56.1.windows.2). Git and the accompanying components retain their [respective licenses](https://gitforwindows.org/FAQ#licenses).

### Build from source

```bash
git clone https://github.com/GDNDZZK/ref.git
cd ref
(cd web && pnpm install && pnpm build)   # needs Node 24 and pnpm; ref-web embeds the result
cargo build --release                    # needs current stable Rust and a C compiler
./target/release/ref
```

The GUI is built separately with CMake and Qt; see [Development](docs/development.md#the-gui).

## Quick start

1. Set an API key; for example, `export ANTHROPIC_API_KEY=...`. `OPENAI_API_KEY`, `DEEPSEEK_API_KEY`, and `OPENROUTER_API_KEY` work too. For other providers, see [Configuration](docs/configuration.md#providers-and-models).
2. Run `ref` in your project directory.
3. Type a task and press `enter`.

To use the desktop frontend, run `ref-gui` in your project directory ([Desktop GUI](docs/gui.md)); for the WebUI, run `ref-web` ([WebUI](docs/web.md)) to open the page.

Keys in the Terminal (TUI):

| Key | Action |
|---|---|
| `ctrl+x m` / `ctrl+x a` | Pick a model / an agent |
| `tab` | Next agent (`build` edits, `plan` plans and only writes `.md`) |
| `ctrl+x l` | Sessions, live and past |
| `ctrl+x w` | Split view of background sessions |
| `esc esc` | Interrupt |
| `ctrl+x h` | All keys and commands |

## Documentation

| Document | Contents |
|---|---|
| [Using ref](docs/usage.md) | Sessions, the TUI frontend, prompts, keybindings, slash commands, split view, stash groups, and multi-session collaboration |
| [Configuration](docs/configuration.md) | Visual editor, profiles, and hot reload; every configuration key: providers and models, agents, permissions, delays, compaction, MCP, commands, instructions, and skills |
| [Tools](docs/tools.md) | What the model can do: file tools, bash, webfetch, image handling, context, and cross-session tools |
| [Desktop GUI](docs/gui.md) | `ref-gui`: installing, starting, the window, split view, conversation, shortcuts, settings, notifications |
| [WebUI](docs/web.md) | `ref-web`: starting, signing in, opening it to the network, using the page, shortcuts, notifications, developing the page |
| [Development](docs/development.md) | Building, tests, crate layout, CI and releases |

## Acknowledgements

- The TUI is modeled on [anomalyco/opencode](https://github.com/anomalyco/opencode).
- Some tools are modeled on [anomalyco/opencode](https://github.com/anomalyco/opencode) and [can1357/oh-my-pi](https://github.com/can1357/oh-my-pi).
- The GUI is adapted from an early version of LightBlueCube/qutie.

## License

[GPL-3.0](LICENSE)
