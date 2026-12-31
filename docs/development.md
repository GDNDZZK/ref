**English** · [简体中文](development.zh-CN.md)

# Development

## Building

You need the current stable Rust toolchain (the code uses edition 2024 and recent language features), a C compiler (needed by the bundled SQLite and TLS library), and [Node.js](https://nodejs.org/) 24 with [pnpm](https://pnpm.io/) for the web frontend.

**Build the frontend first.** `ref-web` embeds the files in `web/dist/`, and its build script stops with an error when `web/dist/index.html` is missing. This applies to every cargo command that compiles the workspace: `cargo build`, `cargo test`, `cargo clippy --workspace`.

```bash
(cd web && pnpm install && pnpm build)
cargo build --release
./target/release/ref
```

The programs end up in `target/release/`: `ref`, `ref-web`, and `ref-server`. Keep each interface next to `ref-server`, because they look for it in their own directory first. Run `pnpm build` again after changing the frontend, then rebuild `ref-web`; cargo notices changes in `web/dist/`.

## Tests

```bash
cargo test --workspace                                         # all crates (needs web/dist, see above)
cargo fmt --all --check                                        # formatting
cargo clippy --workspace --all-targets -- -D warnings          # lints
ref --mock                                                     # TUI against a fake backend
(cd web && pnpm check)                                         # frontend: types, lint, unit tests, generated Theme/Motion files up to date
python3 scripts/e2e.py provider/model "prompt" [cwd]           # end-to-end against a real model
REF_DUMP_REQUESTS=/tmp/dump ref-server ...                     # dump LLM request bodies
```

The `ref-web` tests that start a backend use the `ref-server` binary next to `ref-web` and fail with a hint when it is missing. `cargo test --workspace` builds it; with `cargo test -p ref-web`, run `cargo build -p ref-server` first.

Some tests start `python3` (a fake MCP server) and `bash`. The end-to-end scripts need the Python `websockets` package and a configured model.

## Crates

| Crate | Contents |
|---|---|
| `proto` | Wire protocol between clients and the backend, shared data types, and directory paths. |
| `config` | Loading and merging configuration (opencode-compatible). |
| `llm` | Streaming clients for OpenAI Chat Completions, OpenAI Responses, and Anthropic Messages; error classification and retries. |
| `tools` | Built-in tools: `read`, `edit`, `write`, `delete`, `grep`, `find`, `bash`, `webfetch`, image fitting. |
| `mcp` | MCP client over stdio and Streamable HTTP. |
| `sys` | Operating-system layer: processes, signals, Windows specifics. |
| `client` | Finds the running backend through the instance files or starts the `ref-server` next to the program, or a private `ref-server --mock`. Shared by `ref` and `ref-web`. |
| `server` | `ref-server`: sessions, the agent loop, permissions, compaction, storage, cross-session messaging and the WebSocket API. SQLite schema v6 adds `attachment_store` to bind the database to `attachments/`. It retains v5's `closed_at`, composite `COALESCE(closed_at, updated_at)` indexes, `sessions_fts` FTS5 index and stash groups. |
| `tui` | `ref`: the terminal UI (ratatui). |
| `web` | `ref-web`: serves the web frontend from `web/` (embedded, pre-compressed), signs browsers in, and forwards their WebSocket frames to `ref-server`. See [Web UI](web.md). |

## Protocol notes

The protocol types are in `crates/proto`. Two sets of files are generated from them and checked into the repository: JSON samples of every frame in `crates/proto/fixtures/` (the GUI and the web frontend parse each one in their tests) and the TypeScript types in `web/src/proto/generated/`. `cargo test -p ref-proto` fails when they are out of date; `REF_UPDATE_FIXTURES=1 cargo test -p ref-proto` rewrites them. Both directories are kept on LF line endings by `.gitattributes`.

The TUI, GUI and web frontend exchange JSON frames over WebSocket. On `Hello`, the backend checks `version == PROTOCOL_VERSION` (currently `8`) and rejects mismatches with `code: "protocol_mismatch"`. The only cross-version exception is a full-access `ref-server-cli` connection for `--status` (`ListSessions`) and `--stop` (`Shutdown`).

The version changes for incompatible updates or a new required baseline:

- **8** adds `PreviewConfigReset` for unsaved drafts. For subscribed profiles, `SaveConfigFile` checks `expected_revision` and preserves the subscription.
- **7** added remote config subscriptions and external config profile paths (`SetConfigSubscription`, `RefreshConfigSubscription`, optional `file` and `subscription` fields on `CreateConfigFile`, and `is_external` plus optional `subscription` fields on `ConfigFileEntry`).
- **6** added sequence range paging (`start_seq` / `end_seq` on `Messages`), `RetryNow`, `RunToolNow`, `ResolveSessions`, and Stash group requests (`ListGroups`, `StashAll`, `CreateGroup`, `RenameGroup`, `SetGroupLocked`, `DeleteGroup`, `AddToGroup`, `MoveGroupMember`, `RemoveFromGroup`, `MergeGroups`, `RestoreGroup`, `RestoreGroupMember`) plus `ServerFrame::GroupsChanged` and `ServerFrame::HistoryChanged`.

`SessionSnapshot` and `SessionEvent::Reset` retain an empty `layout_metas` for compatibility and an optional `last_compaction_seq` to track compaction boundaries even outside the loaded window.

`ServerFrame::Response` may carry an optional machine-readable `code` on `ok: false` (for example `no_pending_question`, `no_pending_permission`, `not_found`, `protocol_mismatch`, `dir_not_found`, `read_only`); the human-readable `error` text remains as a fallback. Connections authenticated with `observer_token` receive `readonly: true` in `Hello`, do not count toward idle keepalive or receive global `Toast`/`Notify` broadcasts, and are restricted to live-session read-only RPCs (`Ping`, `ListSessions`, `WatchAll`, `Attach` without a goal and with forced `foreground=false`, `Detach`, `Messages`, `GetImage`, `GetGoalFile`; other RPCs fail with `read_only`). `GetGoalFile` can only read files recorded in `meta.goal_files` of a successful `create_session` / `resume_session` call, and rechecks `read` permission and the per-file size limit.

Frontends fetch history as a contiguous window. `Attach` returns the newest messages and `Messages` returns a page before a given message or a `[start_seq, end_seq)` sequence range according to `limit` (server default `100`, maximum `1000`, and a ~1 MiB per-page byte budget). All three frontends default to a `50`-message window and load adjacent pages or range jumps on demand.

Chat messages carry image stubs (MIME type, size and `id`), not image bytes. The backend's `GetImage` RPC returns image data for a session and image ID after authorization. Observers cannot request Markdown previews. On the web, `ref-web` exchanges an authorized `get_image` result for a link instead of forwarding the bytes over the browser WebSocket. The browser fetches the bytes with a same-origin HTTP GET.

Session history listing (`Request::ListHistory`) supports optional `offset` and `exclude_live` fields (introduced in `PROTOCOL_VERSION = 6`, backward-compatible; `limit` defaults to `100`, capped at `1000`) and returns `{ sessions, total }` with the exact matching count via SQLite `COUNT(*) + LIMIT/OFFSET` (ordered by `pinned_at DESC, COALESCE(closed_at, updated_at) DESC, id DESC`, with reverse-paging optimization for tail offsets `offset > total / 2`). `SessionInfo.closed_at` tracks closure independently without altering `updated_at` (cleared on resume), `HistoryChange` (`Upserted` / `Deleted` / `Pinned` / `Reload`) and `ServerFrame::HistoryChanged { change, total }` push incremental history updates to clients, and `Request::ResolveSessions { queries }` batch-resolves live and persisted session IDs or exact names (`-> { resolved: { [query]: session_id | null } }`).

Additional optional metadata used by clients:
- `Part::Tool.meta.warnings`: array of warning strings on successful `edit` results (e.g. remapped line numbers or stripped `N:` prefixes); omitted when empty.
- `Part::Tool.meta.session_id` and `Part::Tool.meta.message_id`: structured target session and message IDs attached by cross-session tools (`send_message`, `create_session`, `resume_session`, `read_session`, `close_session`, `message_status`) for validated links and direct target-message jumping.
- `PermissionRequest.preview`: optional `EditPreview` (`{ diff, added, removed, truncated }`) on built-in `edit` and `write` permission requests, computed by a dry run when asked (capped at 64 KiB diff text, 400 lines, and 2 MiB source file size; omitted on failure or above the limit).

## The mock backend

`ref-server --mock` is a fake backend for developing interfaces without an LLM. `ref-gui --mock` and `ref-web --mock` start a private one through `ref-client`. (`ref --mock` is a separate, in-process fake and does not use it.)

To run one by hand, keep its stdin open, because it exits when stdin reaches end of file:

```bash
sleep 3600 | ref-server --mock      # prints {"port":N,"token":"...","observer_token":"..."} on stdout, nothing else
```

- **Exit**: stdin end of file, the last client disconnecting, or ctrl-c. It then deletes its temporary directory. A `SIGKILL` leaves `/tmp/ref-mock-*` behind; the next `ref-server --mock` removes leftovers that have a `.lock` file and no running owner (directories from 0.2.0 have no `.lock` and are not removed automatically — clean them up once with `rm -rf /tmp/ref-mock-*` when no mock runs). `--idle-timeout S` changes the second condition: `-1` keeps the mock running after its last client leaves (to show a backend that outlives its windows; stdin must stay open), `S` seconds waits that long. Without the option it exits at once.
- **Workspace**: every session runs in a temporary workspace with sample files (`README.md`, `NOTES.txt`, `src/parser.rs`, `src/lib.rs`, `docs/design.md`, `data/big.log`, `logo.png`, `scratch/src/parser.rs` and `scratch/src/lib.rs`), whatever directory the client asks for, and configuration edits use an isolated `config/` directory inside that temporary root. Your files and `~/.config/ref/` are never touched. Three past sessions are preloaded as history.
- **Models**: `mock/mock-1` (default; 200k context, images, reasoning, variants `low`, `medium`, `high`) and `mock/mock-fast` (64k). There is an extra agent, `reviewer`.
- **Permissions**: `edit` and `write` ask (allowed in `scratch/`). `delete` is allowed after a 5-second delay. `bash` asks, except commands starting with `echo`, `ls`, `cat`, `seq`, `sleep`, `printf` or `awk`, which are allowed, and `curl`, which is denied. `webfetch` is off.
- **Limits**: the mock does not block everything. *Export* writes to the path the client gives, and a `!` shell command runs a real command, so both can reach outside the workspace. Tools that the scripts call only touch the workspace. The directory picker is limited to the workspace, where `~` means the workspace.
- **Scripts**: the first word of a prompt picks a script, case-insensitively. Other text runs `default`. The prompt `help` lists them.

| Prompt | What happens |
|---|---|
| `help` | Lists all scripts |
| `hello` | A one-sentence reply |
| `default` | Any other text: echoes the prompt |
| `markdown` | Headings, lists, a table, a quote, links, code blocks in several languages |
| `reasoning` | Long reasoning, then a short answer |
| `article` | A long article with many code blocks (about 18 s) |
| `slow` | Very slow streaming, about a minute, for frame-by-frame checks |
| `tools` | `read`, reading a missing file (error), `grep`, `find`, an `edit` that needs approval (with diff), `bash` succeeding and exiting with 3 |
| `stream-args` | A `write` whose arguments stream slowly |
| `permission` | An `edit` waiting for approval: `ctrl+enter` (`ctrl+y` in TUI, `⌘↵` on macOS) allow, `ctrl+shift+enter` (`ctrl+s` in TUI, `⌘⇧↵` on macOS) allow for the session, `esc` deny |
| `delay` | A `delete` with a 5-second countdown (`ctrl+enter` / `ctrl+y` in TUI / `⌘↵` on macOS runs now; `esc` cancels) |
| `running` | A `bash` command that prints for 8 seconds |
| `longrun` | A `bash` command that prints `step N/20: tests::parser_NN ... ok` every 10 seconds for 200 seconds, then `All 20 tests pass.` (`esc` cancels). Its output is kept while no window is open |
| `bash-fail` | A `bash` command that exits with 1 |
| `denied` | A call denied by the configuration |
| `cancel` | A command that never ends, for cancelling with `esc` |
| `todo` | A todo list ticked off one step at a time, at about 5, 7 and 9 s, so the ticks can be watched in several windows |
| `image` | Reads `logo.png`; the tool result has an image |
| `long` | A tool with 400 lines of output, then a long answer |
| `retry` | Two 529 errors (retrying), then success (about 6 s) |
| `outage` | Two tools run, then one request fails four times (529, 529, a connection reset, 503) with waits of about 2, 4, 8 and 16 s; then an `edit`, `bash` and the answer (about 30 s) |
| `fail` | A 413 context-overflow error; ends the turn with an error |
| `fill` | Context near 95%; the next prompt compacts first |
| `compact-tool` | The model calls `compact_context` |
| `peer` | Creates a `reviewer` session `helper`, which reports back with `send_message` |
| `everything` | `tools`, `todo` and `image` in one long turn |
| `question` | The model asks two questions (a single choice and a multiple choice, with defaults) and repeats your answers |
| `question-one` | One single-choice question with a default; `enter` accepts it |
| `stale` | A file changes between `read` and `edit`: the real `edit` tool moves the first edit onto the shifted lines and rejects the second one, which is retried after a new `read` |
| `orchestrate` | The main session plans, creates the helpers `scout`, `fixer`, `tester` and `docs`, collects their five reports (the fifth from a `reviewer` it creates last) and ends with a summary (about 25 s) |
| `orchestrate-long` | Like `orchestrate`, but each helper runs one `bash` command that prints its progress every 3 s for 60 to 80 s; the summary ends at about 100 s |

`orchestrate` takes about 25 seconds and needs one approval, for the fixer's `edit`. The timeline is fixed: the helpers appear at 1.5, 3, 4.5 and 6 s, the fixer asks for approval at 6.4 s, the main session is idle at about 7.3 s, and the reports arrive at about 10.5 (`scout`), 12 (`docs`), 15.5 (`tester`) and 16.5 s (`fixer`, 3.5 s after you approve at 13 s). The reviewer is created at 18 s, reports at 21 s, and the summary ends at 25 s. Approving earlier moves the fixer's report and everything after it earlier, and the `fixer` report may then come before the `tester` report. A message you type to `tester` before its report (at about 15 s) changes the report to `Tests added for the parser fix. Also covered: empty input.` A report that arrives while the main session is busy joins the conversation at its next request and is counted all the same. The words in the prompt after `orchestrate` are not used. The other scripts it starts (`orch-scout`, `orch-fixer`, `orch-tester`, `orch-docs`, `orch-review`, `orchestrate-report`) are listed by `help` but are not meant to be typed.

`orchestrate-long` needs one approval too, at about 8 s; with it given at 10 s the helpers report at about 66 (`scout`), 76 (`docs`), 79 (`tester`) and 91 s (`fixer`), the reviewer at 96 s, and the summary ends at 100 s. The main session is idle from 7 s on, and the four helpers are busy until their reports. It can be used on its own. A message from another session is answered by the script named after the conversation's first script plus `-report`, so `orchestrate-long` has `orchestrate-long-report`; a conversation without such a script gets `ack`.

`stale` and `outage` leave the sample files they edit changed, and run again in the same backend: the edits put the names or lines back. `stale` and `outage` work on `scratch/src/parser.rs` and `scratch/src/lib.rs`, a small crate with a function `parse_line`, because edits in `scratch/` and `awk` need no approval. `stale` inserts three comment lines with `awk` (the same on Linux, macOS and Windows; `sed -i` is not) between `read` and `edit`, and changes line 12 of `scratch/src/lib.rs`. What the edit tool answers (`Recovered: file changed since read; line numbers remapped.`, `Edit rejected for ... (tag #..., current #...)`) is its own text. In `outage` the connection reset is a real reset of the socket to the mock provider, so its error line is the HTTP client's (`network error: ... Connection reset by peer`, with the loopback URL). The waits are the engine's backoff with up to 20% jitter around 2, 4, 8 and 16 s.

## The GUI

`ref-gui` is in `gui/` (C++23, Qt Quick, CMake). It is built apart from the Rust workspace. You need a C++23 compiler (GCC 13, a current Clang or Visual Studio 2022), CMake 3.25 and Ninja. The libraries are installed by two scripts in `gui/scripts/` that CI runs too; the versions are pinned in `gui/scripts/versions.sh` (Qt 6.12.0 from the official binary packages through aqtinstall, which includes `Qt6::Svg` and `Qt6::Qml` used for Mermaid and LaTeX math rendering; extra-cmake-modules, KSyntaxHighlighting, QCoro, and on Linux the `fcitx5-qt` Qt 6 input context plugin built from source). For native Mermaid diagram rendering, CMake also embeds `web/node_modules/pele/dist/pele.global.js` (installed by `pnpm install` in `web/`, or overridden with `-DREF_GUI_MERMAID_BUNDLE=<path>`); `-DREF_GUI_REQUIRE_MERMAID=ON` (used in CI and release builds) fails configure if the bundle is missing instead of falling back to highlighted source. For native LaTeX math rendering, CMake builds and embeds `mathjax-svg.global.js` via `web/scripts/build-gui-math.mjs` (using `node` and `mathjax-full` installed by `pnpm install` in `web/`, or a prebuilt bundle via `-DREF_GUI_MATH_BUNDLE=<path>`); `-DREF_GUI_REQUIRE_MATH=ON` (also used in CI and release builds) fails configure if the bundle cannot be found or built instead of falling back to LaTeX source:

```bash
export REF_DEPS_DIR=$HOME/ref-deps                 # default: gui/.deps
gui/scripts/install-qt.sh
gui/scripts/build-deps.sh
cargo build -p ref-server                          # two tests run against the real backend
cmake -S gui -B gui/build -G Ninja \
  -DCMAKE_PREFIX_PATH="$(gui/scripts/qt-dir.sh);$REF_DEPS_DIR/prefix" \
  -DREF_SERVER=$PWD/target/debug/ref-server
cmake --build gui/build
QT_QPA_PLATFORM=offscreen QML_IMPORT_PATH=$REF_DEPS_DIR/prefix/lib/qml \
  ctest --test-dir gui/build --output-on-failure
```

Pass `-DREF_GUI_BUILD_TESTS=OFF` at configure time to skip building the GUI test suite.

**Windows only.** Use an MSVC developer shell with the Windows SDK and MSVC `link.exe` ahead of Git Bash's. Install stable Rust (including Cargo) and run `rustup target add <target>` for the same target as MSVC and Qt: `x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`. CI passes `-DREF_GUI_RUST_TARGET=<target>` to check the selection. Use `-DCMAKE_BUILD_TYPE=Release` or `RelWithDebInfo` for debugging; the guard requires the release DLL CRT (`/MD`), not `/MDd` or `/MT`.

Even with tests off, `cmake --build` builds and statically links the `ref-win-install` startup guard. No prior server build is needed to link the GUI; omit the server command and `-DREF_SERVER` above if skipping backend tests. The first build takes longer: Cargo fetches locked dependencies and compiles them in the CMake build tree. For offline builds, first populate the same Cargo cache with `cargo fetch --locked --target <target>` from the repository root, then set `CARGO_NET_OFFLINE=true`. Missing tools, libraries or a target mismatch fail the build; there is no C++ fallback. Other platforms do not look for Cargo for this guard.

`ref-gui` loads KSyntaxHighlighting's QML module at run time. It sits in `$REF_DEPS_DIR/prefix/lib/qml`, so that directory must be in `QML_IMPORT_PATH` when you run the program from the build folder. A deployed package carries the module itself.

### Deploying

`gui/cmake/Deploy.cmake` holds the install rules. `cmake --install` copies the program and, with Qt's deploy API, the Qt libraries, plugins and QML modules it needs. The QML modules are found by scanning the QML sources for imports, so a new import is deployed without a change to a list. Configure with `-DCMAKE_INSTALL_BINDIR=.` to get a flat folder with `ref-gui` at the top:

```bash
cmake -S gui -B gui/build -G Ninja -DCMAKE_INSTALL_BINDIR=. -DCMAKE_PREFIX_PATH=…
cmake --build gui/build
cmake --install gui/build --prefix stage
scripts/package.sh --version v0.2.8 --target x86_64-unknown-linux-gnu \
  --bin-dir target/release --out dist --gui-dir stage      # needs the Rust build, see above
```

`cmake --install` also removes the Qt Quick Controls styles other than Basic (`gui/cmake/PruneControlsStyles.cmake`): `ref-gui` sets the Basic style, and the scan for QML imports would otherwise deploy all five.

- **Linux**: libraries go in `lib/` and the program has the run path `$ORIGIN/lib`; `qt.conf` points Qt to `plugins/` and `qml/`. `qwayland` is included explicitly alongside `libqxcb.so` (with its `wayland-*` helpers) so Qt picks native Wayland when `WAYLAND_DISPLAY` is set and falls back to `xcb`, and the bundled `fcitx5-qt` plugin lets `QT_IM_MODULE=fcitx` work on both. `gui/cmake/FixLinuxRpath.cmake` runs `patchelf` at install time to rewrite missing or build-machine-absolute RPATH/RUNPATH entries on deployed shared libraries (such as `KF6::SyntaxHighlighting` and its QML plugin) to `$ORIGIN`-relative paths into `lib/`. Plugins that a desktop does not use (QML debugging, embedded displays) are left out.
- **macOS**: `macdeployqt` builds `ref-gui.app`. `package.sh` renames it to `ref.app`, puts `ref-server` into `Contents/MacOS` and runs `scripts/sign-macos-app.sh`, which signs everything again, inner files first, with an ad-hoc signature (there is no developer certificate) and checks it with `codesign --verify --deep --strict`. The `all` archive links its `ref-server` to the one in the app.
- **Windows**: `windeployqt` copies the Qt DLLs; CMake adds the Visual C++ runtime next to `ref-gui.exe`. The package omits the software OpenGL fallback. The program uses the GUI subsystem (no console window) and has an icon and version resource. The static guard needs no Rust runtime or separate DLL. Keep the `.lib`, test probe and maintenance tools out of the GUI stage, `programs.tar.gz`, portable ZIPs and `dist`. On clean x64 and ARM64 builds, compare the `native-static-libs` diagnostic with `gui/cmake/InstallGate.cmake`, review linker warnings and `dumpbin /imports ref-gui.exe`, and check binary size, cold start and the deployed smoke test.

`scripts/verify-gui-package.sh DIR` checks an unpacked `ref-gui` archive and runs on the platform it was built for. CI runs it after packing. It checks that every library resolves without the build machine's environment, that the KSyntaxHighlighting module is there, that the only Controls style is Basic, and that `ref-gui --smoke --mock` connects and reaches `ready` (on Linux under `xvfb-run`). On Linux it also checks what the package asks of the system, and on macOS the signature and that nothing refers to a path outside the app. On Windows it checks that `ref-gui.exe` uses the GUI subsystem.

**Linux requirements.** C++23 needs GCC 13, which Ubuntu 22.04 does not have, so CI builds the Linux GUI on Ubuntu 24.04 while `ref`, `ref-web`, and `ref-server` are still built on 22.04. The program built there needs glibc 2.38: the Ubuntu 24.04 headers turn `strtol` and similar calls into the `__isoc23_*` symbols that glibc 2.38 introduced, and the arm64 Qt that aqtinstall installs is built on Ubuntu 24.04 and needs 2.38 as well (the x86-64 Qt needs 2.34 at most). Building the GUI against an older glibc would need a different toolchain and Qt build, which the project does not have. A program built with GCC 13 needs `CXXABI_1.3.14` from `libstdc++`, which the GCC 12 of Ubuntu 22.04 and Debian 12 does not have. `verify-gui-package.sh` therefore fails when anything in the package needs more than glibc 2.38, `GLIBCXX_3.4.32`, or `CXXABI_1.3.14`; the README states the same numbers. If a newer compiler or Qt raises one, update the constants at the top of the script and in the README together.

## Continuous integration and releases

`.github/workflows/` contains three GitHub Actions workflows:

- **`ci.yml`** runs on pull requests and on pushes to branches other than `release-meta`. Linux runs `cargo fmt --all --check`, Clippy with warnings as errors, `pnpm check`, `pnpm audit --prod` and GUI tests with ASan and UBSan. Rust workspace tests and GUI builds and tests (`ctest`) run on `ubuntu-24.04`, `macos-26` and `windows-2025`. A separate Windows x64 Setup job tests offline fixtures, not production installers.
- **`release.yml`** builds Windows x64 and ARM64 first-install Setup packages only on the first push of the exact new tag `v0.3.0-rc.12` in `GDNDZZK/ref`. No ZIP-only fallback. Other valid tags ship archives only. Manual branch checks: `evidence` parses official PortableGit on both architectures; `real-fixture` adds real installation and removal; `test` builds a dev version, exercises Setup and generates archive checksums. Manual runs never publish or update the index.
- **`release-meta.yml`** runs independently on release events (`published`, `edited`, `deleted`, `prereleased`, `released`) or manual dispatch. It checks out `.github/scripts` from the default branch and runs `publish-release-meta.sh` to sync the `release-meta` branch. It does not build packages. It also verifies rc.12 by downloading the assets before syncing.

For ordinary tags that pass preflight, `release.yml` builds the web frontend once, then runs the Rust build and the GUI build and deployment in parallel for the six targets below. It packs each target with `scripts/package.sh` and checks the GUI archive with `scripts/verify-gui-package.sh`. The publish job generates `SHA256SUMS` and creates a new GitHub Release without replacing an existing one. A separate job syncs release metadata after publication.

| Target | Runner (Linux GUI and packaging) | Archive |
|---|---|---|
| `x86_64-unknown-linux-gnu` | Ubuntu 22.04 (24.04) | `.tar.gz` |
| `aarch64-unknown-linux-gnu` | Ubuntu 22.04 arm64 (24.04 arm64) | `.tar.gz` |
| `x86_64-apple-darwin` | macOS 15 Intel | `.tar.gz` |
| `aarch64-apple-darwin` | macOS 26 (`MACOSX_DEPLOYMENT_TARGET=15.0`) | `.tar.gz` |
| `x86_64-pc-windows-msvc` | Windows Server 2025 | `.zip` |
| `aarch64-pc-windows-msvc` | Windows 11 arm64 | `.zip` |

Each target gets four archives. Every archive holds one folder of the same name with the interface, `ref-server`, both READMEs, the license and `docs/`.

| Archive | Programs |
|---|---|
| `ref-tui-<version>-<target>` | `ref`, `ref-server` |
| `ref-gui-<version>-<target>` | the GUI (see [Deploying](#deploying)), `ref-server` |
| `ref-web-<version>-<target>` | `ref-web`, `ref-server` |
| `ref-all-<version>-<target>` | `ref`, `ref-web`, the GUI, `ref-server` |

To pack by hand after `cargo build --release`:

```bash
scripts/package.sh --version v0.2.8 --target x86_64-unknown-linux-gnu \
  --bin-dir target/release --out dist [--gui-dir stage]
```

Without `--gui-dir` (the folder from `cmake --install`, see [Deploying](#deploying)) no `gui` archive is made and `all` has no GUI.

**Ordinary tag example (not `v0.3.0-rc.12`).** The tag's base version must match `[workspace.package]` in `Cargo.toml`. For example, with `version = "0.2.8"`, `v0.2.8-rc.4` is a prerelease tag. The workflow looks for `.github/release-notes/v0.2.8-rc.4.md`, then `.github/release-notes/v0.2.8.md`, then asks GitHub to generate notes.

**`v0.3.0-rc.12` has no release notes fallback.** It requires a regular, non-symlink `.github/release-notes/v0.3.0-rc.12.md` linking to that tag's `docs/third-party-notices.md`. Both architectures must pass production install/uninstall, offline and real Git tests. A read-only job checks 24 archives and two unsigned installers. Publication recomputes the same `SHA256SUMS` and creates one 27-asset prerelease, not latest. Only after checking flags, names and downloaded bytes does the index advance, leaving the stable pointer unchanged.

For tag builds, `release.yml` strips the leading `v` for the display version (`0.2.8-rc.4` in the example). Rust receives `REF_VERSION` at compile time (`ref_proto::APP_VERSION`); CMake receives `-DREF_GUI_DISPLAY_VERSION=...` for `REF_GUI_VERSION`, macOS `CFBundleShortVersionString` and Windows `ProductVersion`. Manual `test` builds use `<cargo_version>-dev.<first 7 SHA characters>`.
