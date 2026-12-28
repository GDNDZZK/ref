**English** · [简体中文](gui.zh-CN.md)

# Desktop GUI

- [Installing](#installing)
- [Starting](#starting)
- [The window](#the-window)
- [Split view](#split-view)
- [Floating ball](#floating-ball)
- [The conversation](#the-conversation)
- [The input box](#the-input-box)
- [Notifications](#notifications)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Settings](#settings)
- [Known limits](#known-limits)
- [Files and backend](#files-and-backend)
- [Building and developing](#building-and-developing)

`ref-gui` shows ref in a desktop window (Qt Quick). Like `ref` and `ref-web` it only displays sessions: they run in `ref-server`, so a session can be open in the terminal, the GUI and a browser tab at the same time. When `--server` is absent and no default `backendUrl` is saved in `gui.json`, `ref-gui` connects to a running local backend or lazily starts the `ref-server` bundled in its own folder; a backend started this way exits when the last client disconnects.

## Installing

Download `ref-gui-<version>-<platform>` (or `ref-all-…`) from the [latest release](https://github.com/GDNDZZK/ref/releases/latest); [Installation](../README.md#installation) in the README lists the platforms and what each system needs. The archive holds one folder:

| System | Contents |
|---|---|
| Linux | `ref-gui`, `ref-server`, `lib/`, `plugins/` and `qml/` (Qt and the other libraries), `qt.conf`, `ref-gui.desktop`, `ref.svg` |
| macOS | `ref.app`, which holds `ref-server` and all libraries |
| Windows | `ref-gui.exe`, `ref-server.exe`, the Qt and Visual C++ runtime DLLs, `plugins\` and `qml\` |

Keep the folder together and run the program from where it is; moving the whole folder is fine. No installation or administrator rights are needed. Everything the GUI needs besides the system's own libraries is in the folder, so it does not use a Qt that is installed on the system.

On Linux the program needs glibc 2.38 and the C++ runtime of GCC 13 (Ubuntu 24.04, Debian 13, Fedora 39, Arch and newer). It runs natively on Wayland (selected automatically when `WAYLAND_DISPLAY` is set) and falls back to X11 or XWayland.

## Starting

```bash
ref-gui                       # open in the current directory (no session started yet)
ref-gui ~/src/project         # open with another default directory
ref-gui -c                    # continue the most recent session for this directory
ref-gui -s ses_01a1…          # open a session by id (live or from history)
ref-gui -w                    # start in the split view
ref-gui --agent plan --model openai/gpt-5#high
```

| Option | Meaning |
|---|---|
| `DIR` | Default directory for new sessions (default: the current directory). |
| `-c`, `--continue` | Continue the most recent session for this directory. |
| `-s`, `--session ID` | Open a session by id, live or from history. |
| `-w`, `--watch` | Start in the [split view](#split-view) of the live background sessions. |
| `--agent NAME` | Default agent for new sessions. |
| `--model provider/model[#variant]` | Default model for new sessions. |
| `--goal TEXT` | Initial session goal text (sent once on startup create or attach). |
| `--goal-file PATH` | Attach a goal file (repeatable; relative paths resolve against `DIR`). |
| `--server ws://host:port` | Connect to this backend instead of finding or starting one. |
| `--token T` | Token for `--server`. Needs `--server`. |
| `--mock` | Use a private fake backend with canned scripts (for development, see [The mock backend](development.md#the-mock-backend)). Cannot be combined with `--server`. |
| `-V`, `--version`, `-h`, `--help` | Version and help. |

Without `-c` or `-s`, `ref-gui` opens in the empty workspace state (*No session open*) without creating a blank session (`--smoke` prints `ready` when no session flag is passed, or `attached <id>` with `-c` / `-s`). The window title is `ref`. On Windows `ref-gui.exe` is a window-only program: it opens no console, so `--help` and `--version` print nothing there.

## The window

The window has a sidebar on the left and the content on the right: one session, the empty workspace (*No session open*, with *New session in folder…* and *New session*), or the [split view](#split-view).

- **Running** lists the live sessions of this window (newest first by default). Long-press (~280 ms) and drag a row vertically to reorder live sessions (auto-scrolling when needed); newly created sessions appear at the top, and the custom order is remembered (`sidebar.runningOrder` in `gui.json`). **History** lists the sessions the backend has saved—sorted by pinned status first and then `closed_at ?? updated_at` (closing sets `closed_at` without altering `updated_at`, and resuming clears it)—using fixed-height (`44 px`) virtual scrolling and loading pages of 50 entries on demand as you scroll; incremental `HistoryChanged` updates insert, update, or remove rows smoothly when at the top without resetting cached pages, and freeze visible rows while scrolled away (updating the count until you return to the top), while the search box and filters query the full backend history. A click opens a session; clicking the already-open session again in single view, choosing *Move to background* from its right-click menu, or running `/detach` (`/background`, `/leave`, or Command Palette → *Move session to background*) detaches it to the background without stopping it and returns to *No session open*. In split view (when no tile is zoomed), clicking the already-focused tile's row in *Running* clears tile focus. Double-click a running session, or use the right-click menu, to rename or close it. The right-click menu of a history entry deletes it.
- Both running sessions and history entries use the same title rule as the terminal UI and Web UI: `title` (on one line), else peer `name`, else directory name, else session `id`. When a session has a non-empty peer `name` that differs from its displayed title, the second line appends it (for running rows, whenever the row is not showing an active status such as waiting, retrying, compacting, or error). In split view, sessions shown as tiles display a left color bar in *Running*—using their root-task palette color for spawned sub-sessions and muted grey for user-created sessions. The *Running* list is as tall as its rows and scrolls only when *History* would get fewer than three rows.
- To the left of *New session* (which creates a session in the workspace's default directory), the `36×36` **Stash** button shows the stashed group count inside the icon when at least one group exists: left-clicking stashes all running sessions into a new group (or opens the Stash dialog when none are running), and right-clicking opens the Stash dialog directly (also via `/stash [name]` or `/stashed` / `/stash-groups`). The two-column *Stashed groups* dialog puts *Running* on the left and *Stashed groups* on the right, with drag-and-drop and action menus to create groups, stash all, rename inline, lock or unlock groups, reorder/move/copy members, merge unlocked groups, drag a member to the Running column to restore it (or outside both columns to remove it), or restore a member or an entire group as background live sessions. The folder button on the right, or *New session in folder…* / *New session in another folder…*, asks for a directory first and updates the workspace's default directory to that folder.
- Closing a session that is still working asks for confirmation first (including from the sidebar and the *Sessions* dialog); its conversation stays in history. Closing the last open session returns to *No session open* instead of starting a new one (and in split view, closing the held foreground session clears it without pulling a background tile out of the grid).
- The sidebar can be hidden and shown again (Ctrl+Shift+B) and resized by dragging its right border (210–480 px; double-click the edge to reset to 264 px). Click a *Todo*, *Running*, or *History* header (or press Space / Return / Enter when focused) to collapse or expand that section; collapsed sections give their vertical space to the remaining expanded ones. Drag the horizontal divider between *Todo* and *Running* or between *Running* and *History* vertically to adjust section heights (double-click a divider to return to automatic sizing). Sidebar visibility, width, section fold states, and custom section heights are remembered.
- At the top of the sidebar, above *Running*, the *Todo* section shows the to-do list of the session you are looking at (in the split view, of the focused tile) with the number of items done, like *Todo 2/5*; cancelled items count in neither number. Long items wrap, the list scrolls once it reaches its height limit (a third of the sidebar by default, or the custom dragged height), and the section is hidden while the session has no to-do list.
- The command palette (Ctrl+P) lists every command and filters as you type. Commands that take no argument run at once; choosing *Rename the session*, *Change this session's working directory*, *Export transcript as markdown*, *Set or cycle model variant* or *Close live sessions* opens its dedicated dialog directly, and pressing Esc while entering custom-command arguments returns to the command list. It holds the same commands as the `/` list in the input box, including your [custom commands](configuration.md) (group *Custom*). Without a shortcut: *New session in another folder…*, *Move session to background* (`/detach`), *Rename the session*, *Change this session's working directory*, *Close live sessions*, the `peers` commands, *MCP servers*, *Configuration* (`/config`) and *Reload configuration* (`/reload`). There are no `/editor` or `/exit` commands.
- *Configuration* (`/config` or `/configuration`, the configuration button in the sidebar footer, or *Settings* → *Edit ref.json…*) opens the 860 px six-section visual and raw JSONC editor for global `ref.json`, with `profiles.json`-backed multi-profile switching, external profile paths, remote URL subscriptions (*+ New* → *From URL* or *Subscribe*), and Ctrl+S to save; saving, creating, activating/switching, or deleting profiles only persists files on disk without interrupting running sessions, and creating a new profile adds it to `profiles.json` without overwriting the currently active file (removing an external profile only removes its manifest entry and keeps the source file). Click *Reload* to apply the active configuration across live sessions and MCP servers, refresh an inactive subscribed profile from its URL, or re-read an inactive local profile from disk (or run `/reload` / `/reload-config`). See [Graphical editor and profiles](configuration.md#graphical-editor-and-profiles).
- **Backend switching:** `/backend` (`/server`), *Settings* → *Backend* → *Switch backend…*, or the *Switch Backend…* button on the disconnected status pill opens the *Switch backend* dialog to connect to another `ws://` / `wss://` endpoint temporarily, save it (with an optional token) as the default in `gui.json`, or restore local automatic discovery.
- If the running backend is older than the GUI, a banner at the top of the content offers *Restart backend*. The button is disabled while a session is running or waiting for permission. The restart stops the backend; the GUI then starts the installed one again.
- After the backend stopped with sessions open (a crash, a power loss, `ref-server --stop`), a card under *Running* offers them back: *Restore 2 sessions from last time?*, up to five session names each tagged *Interrupted* (the stop cut its turn short) or *Idle*, and *Restore* / *Ignore* buttons; it stays visible while *Running* is folded. *Restore* loads all offered sessions—an interrupted one gets a reminder and starts a new turn; tool calls that were cut off show as cancelled and are not rerun (see [Sessions and the backend](usage.md#sessions-and-the-backend)). *Ignore* leaves them in history. Views that still show an offered session stay open until then, showing it as idle without the prompts queued or the question pending before the stop; the backend refuses Stop, Retry, *Run now* and permission or question answers meanwhile. Sending a prompt, changing the model, agent, variant, directory, title or goal, compacting or closing attaches the session first, which ends the offer everywhere and closes the other offered views. Another frontend's answer counts the same: a view stays open exactly when its session is live again. After a restore, an empty workspace outside split view opens the session some frontend had in front when the backend stopped. Sessions that could not be restored are listed in an error message.
- A message in the corner reports errors of sessions you are not looking at and the result of actions such as an export.
- The *Sessions* dialog (Ctrl+Shift+L or `/sessions`) filters between *All*, *User-created*, and *By creator* of the selected row, marks spawned sessions with their creator, and searches creator names and ids alongside session names, titles, and directories.

## Split view

The split view (Ctrl+Shift+W, the button at the top right, or `ref-gui -w`) shows one tile per background session: the live sessions that no other client has open, excluding the current foreground session (which stays hidden until you leave split view). Split view starts with no tile focused; click a tile or press Alt+arrow keys to focus it, and click the focused tile's header or empty background to deselect. Tiles for sessions spawned by another session show a `⟲ <root>` chip in the header and tint unfocused borders and status dots by their root task; user-created tiles stay unmarked. Tiles are ordered by task tree, so that a session and the ones it spawned read as one block: the tiles of one root task come together (closed ancestors included), the groups go by their oldest tile, and inside a group a parent comes before its children and siblings by creation time, with the sessions that have no tile counted too, so that the tiles spawned under a closed, current or elsewhere-open session stay together. The grid snakes—every other row runs right to left—so that a group is not cut at the end of a row. Only the focused tile shows its input box (as in the terminal UI), so the others have room for the conversation; they keep the status line and the queue of waiting messages, and a draft, attachments and shell mode survive while the box is hidden. The sidebar selects the session of the focused tile, and marks all tiles with a bar; commands act on the focused tile. Double-click a tile's title bar, or use its zoom button (Ctrl+Shift+Z), to enlarge it. Leave the zoom with Ctrl+Shift+Z or the *Leave zoom* button at the top right. Esc does not leave it, because Esc belongs to the input box, to permission questions and to the model's questions. With no background sessions the view says so.

A centered **creator filter capsule** in the top bar filters split tiles by direct parent (*All*, *User-created*, *By `<creator>` ×*, plus a creator menu); right-clicking a tile header also offers *Filter tiles by `<creator>`*, *Filter tiles spawned by `<title>`*, *Filter spawned history*, and *Show all tiles*. Clicking the *Jump to latest* button on an unfocused tile scrolls it to the bottom without focusing the tile or opening its input box.

### Observer mode

Connecting with a backend's observer token—via `ref-gui --server ws://host:port --token <observer-token>` or *Switch backend…*—enters **Observer mode** (read-only):

- The top-left shows the `Observer` badge and the top-right shows *Switch backend* (only the *Switch backend* dialog is accessible; switching back to a writable token restores full mode).
- The window locks into the split view of all live sessions (including sessions attached by other clients, with full headers and live-session transcript scrolling). Clicking or zooming a tile opens a full-screen read-only view; pressing `Esc` (or clicking *Leave zoom*) returns to the split grid, and closing the zoomed session exits zoom automatically.
- Sidebar, composer, *Close* / *Undo* / permission / question action buttons, floating ball, write shortcuts, slash commands, and notifications are hidden or disabled.

## Floating ball

Click the floating ball button (`float-20`) in the top-right bar, press Ctrl+Shift+F, or run `/float` (`/floating`) to hide the main window and enter the 2-state always-on-top floating ball mode (where supported by the desktop environment; Wayland compositors govern stacking and placement):

1. **Floating ball (`56×56`):** a compact circular always-on-top ball showing the aggregate status dot and running session count, with hover highlight feedback. Drag to reposition (saved under `floatingBall` in `gui.json`); right-click for *Open mini panel*, *Return to full window*, or *New session*.
2. **Mini chat panel (`380×520`):** clicking the ball expands the same window in place, anchored inward from the ball's screen corner across monitors. When no foreground session is open it mirrors the sidebar with both **Running** (close, pin, rename, drag-to-reorder) and **History** (search, filter, pin, delete) sections without auto-attaching any session; when a session is open it shows a compact single-session pane with a *Move to background* button, session switcher pill, *New session*, *Collapse to ball*, *Return to full window*, and a busy-guarded *Close* button. Clicking the blank title bar area always hides the input box so the panel keeps only the status line (with no separate restore bar); while hidden, clicking any non-interactive area of the foreground pane (matching split view tiles), pressing Enter, or typing any printable key restores and focuses the input box. Modal dialogs (agent/model/variant pickers, close/delete confirmations, etc.) and toasts open directly inside the mini panel.

Clicking a desktop notification while in floating mode restores the full window and opens the session.

## The conversation

- Your prompts, the model's replies, its reasoning and its tool calls appear in one column. Under every message a small line shows who wrote it (agent, model, variant), how long it took and the tokens used (input including cache reads and writes, and output). Interrupted and failed messages are marked. The line shows *Copy* on hover, and *Undo* on your own messages.
- Markdown tables render as styled bordered cards with header shading, horizontal scrolling when wide, a hover *Copy* button, and independent cell text selection.
- Fenced `mermaid` code blocks render natively as theme-matched diagrams (all Mermaid 12.1.0 built-in charts via `pele`, rasterized via Qt's built-in `QJSEngine` and `QSvgRenderer` on a worker thread that destroys the idle engine after 60 s to reclaim memory). You can toggle between *Diagram* and *Source*, fall back cleanly to source with an error banner on syntax errors, or click the diagram to zoom and pan in the lightbox.
- Markdown prose, reasoning, and rich-text tool cards support CJK-friendly CommonMark emphasis (such as `**“...”**` adjacent to CJK punctuation).
- Display LaTeX math blocks (`$$...$$` and `\[...\]`, single-line or multi-line outside fenced code, including openers like `$$\begin{aligned}` and `\[\begin{aligned}`) render natively as theme-matched, borderless, transparent centered SVGs (via MathJax SVG in `QJSEngine` and `QSvgRenderer`, reusing the 60 s idle engine reclamation). Hovering shows a top-right *Source* / *Formula* toggle and *Copy* toolbar, while viewing LaTeX source or encountering a syntax error switches to a framed source card (with an error banner on failure); wide formulas scroll horizontally. Inline `$...$` (Pandoc-style, ignoring currency like `$5 and $10`), `$$...$$`, and `\(...\)` formulas outside code (in prose, reasoning, and table cells) also render as `UiScale`-aware HiDPI (`>= 2x`), pixel-grid-aligned inline SVGs once streaming finishes, falling back seamlessly to readable Unicode math notation during streaming, when MathJax is unavailable, or on LaTeX syntax errors.
- Vertical scroll areas across the GUI (the conversation, sidebar lists, split grid, dialogs, configuration editor, pickers, and input fields) share unified smooth wheel acceleration and touchpad inertia physics (`SmoothScroller`), with nested scrollables automatically handing off to their outer container at bounds. The conversation view follows the end while the model writes; scroll up (wheel, touchpad, scroll bar) to stop following (a *Jump to latest* button appears), and scroll to the end to follow again.
- When a session opens, only the newest contiguous window of real messages is loaded (no skeleton placeholders). The window size is configurable under *Settings* → *Message window* (saved as `messageWindowSize` in `gui.json`, default `50`, step `50`; `0` disables eviction and loads all history). A single page request fetches `min(W, 1000)` messages (`100` when `W = 0`). Scrolling near the top or bottom (or clicking *Load older messages* / *Load newer messages* / *Jump to latest*) loads adjacent pages automatically, and `2×W` hysteresis eviction trims the opposite end once resident messages exceed `2×W` (exempting unfinished messages and releasing cached images for evicted messages); returning to live follow trims back to the tail window. A right-side single-thumb scrubber reflects the position across `totalMessages` with a constant thumb height while scrolling and a strictly monotonic viewport-boundary message-coordinate progress formula (`0%` at the top, `100%` at the bottom) to eliminate jump-back jitter: dragging shows a floating `N / total` preview bubble with zero network requests and jumps to the target message on release (retrying automatically from the target sequence if backend byte-capping truncated the initial range). Failed loads show the error and let you retry.
- After a compaction a divider marks where the model's context starts. Messages above it are dimmed: you can still read them, but the model no longer sees them. The divider's summary folds and unfolds. The latest compaction boundary (`last_compaction_seq`) is tracked persistently across pagination and window eviction, so messages before it remain dimmed even when the divider itself is outside the loaded window.
- Messages carrying a goal injection snapshot (`goal_context`) display a compact, default-collapsed *Goal injected* pill (with image count when attached) below the user message or compaction divider without altering message or copied text. Expanding lazily parses the `<session_goal>` snapshot into monospaced file path headers, omission badges (with human-readable byte sizes when available), `ProseText` Markdown bodies, and an attached-image hint row when `goalImageCount > 0`. Dynamically loaded subdirectory instruction messages (`instructions`) render as a dedicated default-collapsed *Loaded instructions* pill showing a shortened path summary; expanding lazily parses `<instructions path="...">` sections into monospaced path headers, omission badges with byte sizes, and `ProseText` Markdown bodies separated by hairline dividers. Compaction summaries stream as Markdown while compacting.
- Messages that did not come from you are marked: from another session (*message from "name"*), created by a parent session (*created by "name"*), a system reminder, or the output of a `!` shell command. Messages from other sessions and parent sessions start collapsed to their header row, strip the protocol envelope lines, render full rich content (Markdown, inline and display LaTeX math, syntax-highlighted code, Mermaid diagrams, tables, and safe links) when expanded, and—when the source session still exists in live, recent history, or on-demand backend lookup (`resolve_sessions`, falling back to the local cache on older servers)—turn only the quoted session name into a clickable jump link to open the source session and scroll to the originating `send_message` / `resume_session` / `create_session` call (clicking the icon, prefix, suffix, or header space toggles folding; missing sessions render as plain non-clickable text). When you switch the agent, a reminder tells the model about it.
- Reasoning blocks open while the model thinks and fold when it is done. Click the header to open or fold one; the commands *Toggle expanded thinking* (Ctrl+Shift+R) and *Toggle expanded tool details* (Ctrl+Shift+O) do all of them at once and override the blocks you opened by hand.
- The line above the input box shows what the session is doing (Working, Running tools, Compacting context, Waiting for your permission, Waiting for your answer) with the time of the current turn, a countdown with a clickable retry icon button when a request is being retried (click, or press Enter/Space when focused, to retry immediately), and a small bar for how full the model's context is. The bar turns yellow when compaction is recommended and red when compaction will trigger automatically; hover for the numbers. When the session has a to-do list, the line also shows the item being worked on (else the next pending one) and how many items are done, like *Check the workspace · 1/3*, and a green *✓ 3/3* when all are done; cancelled items count in neither number, in the sidebar and tile badges too. Clicking the status line's to-do area opens the whole list above the line; Esc, a click elsewhere, or switching to another session closes it. The conversation's own errors show at its end until you send the next prompt.
- The status line also shows a clickable `N / total` message position next to the context meter (opening a jump popover with `−`/`+` stepper, *Top*, *Bottom*, and *Go*) and scrolls horizontally by drag or mouse wheel when the pane is narrow.

**Tool cards**

- Every tool call is a card: a state mark, the tool's icon and name, what it is for, one line from its arguments (command, path, pattern, URL, …), the state, how long it took and when it started. Click the header to open it. Failed calls show the first line of the error when folded. Collapsed `edit` and `write` cards show the path, `+`/`-` counts, the first 8 diff rows (with `+N more`), and any edit warnings; finished `question` cards show a compact summary of the chosen answers when collapsed.
- Open cards show what is useful for the tool: raw Input, the full diff (plus any edit warnings) and Output for edits and writes; the command, configured `timeout` (clamped to `3600s`, `no timeout` for `0`, defaulting to `120s` while running or waiting) and `cwd` even before completion, plus output and exit code for bash (a non-zero code is a red label; timeout, cancel and truncation have labels too); a single-row horizontally-scrollable query criteria bar (`QueryBox`, with copyable pattern and active filters while running, on zero matches, and with results) plus numbered lines (matches highlighted, gaps marked) for `grep`, and the same `QueryBox` bar plus paths for `find`; status code, type and size for webfetch with *Open in browser*; and for cross-session tools (`send_message`, `create_session`, `resume_session`, `read_session`, `close_session`, `message_status`) a clickable target session name when that session exists—resolving older sessions beyond the 200-entry history cache on demand via `resolve_sessions`—to jump directly to the delivered message or spawned initial prompt (staying non-clickable when the session does not exist), plus full rich-text rendering (Markdown, inline and display LaTeX math, syntax-highlighted code, Mermaid diagrams, tables, and safe links) for sent messages and prompts. The to-do list of a `todo` call is always open. Anything else shows its input and output as text.
- Long output is cut to 200 lines with *Show N more lines*; code lines scroll sideways. A bash call that is still running shows its last 20 lines. Output has a *Copy* button.
- A tool that is waiting for a delay shows a ring, a *Run now* button (Ctrl+Enter, or Cmd+Enter on macOS), and a *Cancel* button (Esc). Clicking *Run now* or pressing Ctrl+Enter (Cmd+Enter on macOS) skips the remaining countdown and runs the tool immediately; clicking *Cancel*, or pressing a single Esc (after any open popup or shell mode), stops the turn before the tool runs.

**Permissions**

- A call that needs your permission opens by itself and shows the command or path (for `edit` and `write`, a *Preview* diff computed when the request was created) with three buttons: *Allow* (Ctrl+Enter, or Cmd+Enter on macOS), *Allow for session* (Ctrl+Shift+Enter, or Cmd+Shift+Enter on macOS), *Deny* (Esc). With the session focused, you can also press Ctrl+Enter, Ctrl+Shift+Enter (Cmd on macOS), or Esc—even while the cursor is in the input box (Esc still closes an open completion list or leaves shell mode first). Permission keys respond immediately without a 350 ms delay and do not block normal typing or plain Enter in the input box; holding a key down does not answer the next request. When several calls wait, the oldest is answered first and the card says *+N more waiting*. In the split view the keys go to the focused tile.

**Questions**

- When the model asks you something (the `question` tool), a card appears between the conversation and the status line of that session, in the single view and in every split-view tile, focused or not. Its title is `?` and the short heading of the question, followed by the question and the choices. Each choice has a number and a description; the default one is marked *(default)* and preselected. The card grows with its content and scrolls when the pane is too small. The sidebar, the tile header and the status line show *Waiting for your answer* with a question mark icon.
- One question with a single answer is a plain list: a click (or Enter) on a choice answers at once. Several questions, or one with several answers, get a tab per question and a last tab *Confirm*. On a single-answer tab a click picks the choice and moves to the next tab; on a multiple-answer tab, the choices are check boxes with the defaults ticked. *Confirm* lists the answers and marks questions without one as *Unanswered*; *Submit* (or Enter) sends them, leaving unanswered questions empty.
- The last choice, *Type your own answer*, is there when the backend takes free text. It turns into a text field: Enter takes the text (empty text takes nothing), Esc goes back to the list. With a single answer the text replaces the picked choice; with several answers it is added, and choosing the row again takes it back.
- *Dismiss*, or Esc, gives no answer and the model carries on without one. While an answer is on its way the card is dimmed (*Sending…*) and goes when the backend reports the question resolved. If the backend refuses the answer, the reason shows in the session's message at the top and the card stays. If another window or the terminal UI answers first, the card disappears without a message.
- The keys: ↑ ↓ or j k move the highlight (it stops at the ends), Enter or Space picks or ticks the highlighted choice, 1 to 9 select a choice by its number, ← → and Tab or Shift+Tab switch tabs, Esc dismisses. They work 350 ms after the question appears (and again 350 ms after a tile gets the focus or is zoomed or another session is shown), with the session focused (in the split view, the focused or zoomed tile), also while the cursor is in the input box. Until the question is answered other typing does not reach the input box (Ctrl and Alt shortcuts and editing keys still work), and a held key does not answer. While you type a custom answer the keys belong to the text field. The mouse works in every tile.

**Images**

- Pictures you attach and pictures a tool returns show as small thumbnails, 72 px high. Click one to see it large over the conversation; Esc, clicking outside the picture, or clicking the close button closes it and returns the cursor to the input box. Pictures are fetched from the backend when needed, and cached images for a session are released immediately when the session closes (as well as when messages are evicted from the active window).

- Markdown images (`![map](./图/map.png)`) load automatically when visible after a successful assistant reply, including in history, tables, references and links. JPEG, PNG, GIF and WebP are supported up to 20 MiB; the desktop viewer shows a still frame. Click a thumbnail to enlarge it and use the arrow keys to browse it alongside attachments. Use **⧉** to copy the address, **↗** for the original web address, and *Open link* for a surrounding link. If loading fails, check the source or permissions and click *Retry*. A preview reflects the file or URL when fetched, not a saved copy.
- **Privacy:** `ref-server`, not your desktop, reads the image. Relative paths (including `../`) use that session’s working directory on the server. Absolute paths and `file:///` also refer to the server. The same `read` rules apply inside and outside the working directory, **allowing access by default**. A user with normal access to a session may therefore see readable images outside its project. Observer mode does not request Markdown previews.
- Public HTTPS requests and redirects, including cross-domain redirects, use `webfetch` permission at each hop. Each site sees the server’s outbound IP, request time and its URL parameters. A tracking URL can reveal when you read a reply. Restrict [permissions](configuration.md) for `webfetch` or `read` to prevent automatic access (*ask* and *deny* both block previews without a prompt). These rules also affect the tools.

**Undo**

- *Undo last prompt* (the button under your message, or Ctrl+Shift+U) takes the conversation back to before that prompt and puts the prompt, with its pictures, back in the input box to edit and send again. The removed messages fade out. Files the model changed are not restored.

**Links and untrusted content**

- Links in messages open in your browser, only for http, https and mailto addresses. Ordinary links, bare URLs, code and HTML image tags do not trigger previews. A link to a sharing or sign-in page is not a direct image.
- Hovering a link in a message shows where it leads. A link that will not open is marked "Blocked link".

## The input box

| Key | Action |
|---|---|
| Enter | Send (or in `/cd`, `/export` and `!` shell mode, run the typed text unless a completion was explicitly selected with ↑/↓). On a standalone `/` completion list, Enter executes the selected command directly. While the session is busy the prompt waits in a queue above the input box. |
| Shift+Enter, Ctrl+J | New line. |
| Tab, Shift+Tab | Next or previous agent (outside shell mode). In `/`, `@` and `!` shell mode, Tab completes (without adding a trailing space on standalone slash commands, and drilling into subdirectories on paths). |
| Ctrl+T | Cycle the model's variants. |
| Esc, Esc | Interrupt the running turn (the second press within 1.5 seconds). A first Esc closes an open list, leaves shell mode (keeping any typed text), or, when a tool call waits for its delay, stops the turn before the tool runs. |
| ↑, ↓ | Walk through the prompt history (filtered to `!` entries in shell mode): ↑ from an empty box or from the start of the text, and while browsing from the first line; ↓ from the last line while browsing. |
| Ctrl+C | Without a selection, empties the input box (text of 20 characters or more goes to the history first). With a selection it copies. |
| `!` at the start | Shell mode: the line runs as a shell command, with `!` history + `$PATH` binary completion for commands (including after `VAR=val` assignments and command wrappers such as `sudo`, `env`, `nice`, and `timeout`) and file/directory completion for arguments. Backspace on an empty box or Esc leaves it. |

On macOS, Ctrl in this table is Cmd.

- The tags under the box show the agent, the model and the variant. Click one to choose; a tag changes only after the backend has confirmed. Press Ctrl+T to cycle the variant directly, Ctrl+Shift+T to open the variant picker, or click the variant tag.
- `/` triggers command completion both at the start of the box and mid-text after whitespace, matches case-insensitively (including singular aliases `/model` and `/agent`, `/models <m>`, `/agents <a>`, `/variant <v|default>`, `/sessions <s>`, `/close-session <s…>`), and completes arguments for `/cd`, `/export`, `/models`, `/agents`, `/variant`, `/sessions` and `/close-session` (plus `@file` inside custom command arguments). Standalone commands (all built-ins except `/rename`) complete without a trailing space on Tab and run on Enter; unknown single-word `/foo` inputs are blocked with a warning toast and fuzzy suggestion instead of being sent as a prompt. `@` lists files under the session's directory (`.gitignore` is respected) and inserts `@path `.
- `/goal` (`/goals`) supports `show`, `text`, `add`, `files`, `remove`/`rm`, and `clear [text|files]`, with argument completion for subcommands, workspace file paths (via `list_files`, quoting paths with spaces), currently bound goal files for `remove`, and `clear` scopes.
- Images and files: paste an image from the clipboard (Ctrl+V), paste a file path or `file://` address, or drop any file on the box. Supported images (PNG, JPEG, GIF and WebP, up to 20 MiB each) attach as a clickable thumbnail above the text (click to preview, zoom, pan, and step through attached images in the lightbox, or hover to remove) and insert an atomic `[Image N]` token in the text (numbered per draft from 1 once empty, kept in sync across undo/redo, with the cursor stepping over it, selections expanding across it, and Backspace/Delete removing the whole token), as in the terminal UI; other existing local files insert their path at the cursor.
- The prompt history is the file `prompt-history.jsonl` in the state directory (500 entries) and is shared with the terminal UI. Shell lines are saved with their `!`.

## Notifications

The GUI can show a system notification when a session you are not looking at needs a tool permission, asks a question, finishes a turn, or ends a turn with an error. A session counts as not looked at when it is not on screen, or when the window is not in the foreground. A click on the notification opens the session. The title is the session's title (`ref` when it has none); the text is *Waiting for permission to use {tool}*, *Asks: {question}* (the first question), *Finished* or *Stopped with an error: {error}*.

Under *Settings* a master switch and three kinds (a session waits for you, for a permission or a question; a turn finished; a turn ended with an error) choose what is shown. If the system cannot show notifications, the settings say so and the taskbar icon flashes instead.

| System | Mechanism |
|---|---|
| Linux | The desktop notification service (`org.freedesktop.Notifications`). Not available when no such service runs. |
| Windows | Toast notifications. The program registers its own AppUserModelId under `HKCU`; Windows shows toasts only when the Start menu has a shortcut for ref. |
| macOS | UserNotifications. Available only in the packaged `ref.app`, after you allow notifications for it. |

When another interface is the one you use, only that one is notified: the backend sends each notification to one client.

## Keyboard shortcuts

On macOS, Ctrl in the table is Cmd. The letters are the same in the [Web UI](web.md#keyboard-shortcuts), which uses Alt instead of Ctrl+Shift.

| Command | Shortcut | `/` command |
|---|---|---|
| Command palette | Ctrl+P | |
| New session (same directory) | Ctrl+Shift+N | `/new` |
| Switch session (live and history) | Ctrl+Shift+L | `/sessions` |
| Switch model (this session only) | Ctrl+Shift+M | `/models` (`/model`) |
| Switch agent | Ctrl+Shift+A | `/agents` (`/agent`) |
| Cycle model variant | Ctrl+T | `/variant` |
| Set or cycle the model variant | Ctrl+Shift+T | `/variant` |
| Undo last prompt | Ctrl+Shift+U | `/undo` |
| Close this session | Ctrl+Shift+K | `/close` |
| Export transcript as Markdown | Ctrl+Shift+X | `/export` |
| Copy last assistant message (raw text) | Ctrl+Shift+Y | `/copy` |
| Toggle expanded thinking | Ctrl+Shift+R | `/thinking` |
| Toggle expanded tool details | Ctrl+Shift+O | `/details` |
| Split view | Ctrl+Shift+W | `/watch` |
| Toggle sidebar | Ctrl+Shift+B | `/sidebar` |
| Toggle floating ball | Ctrl+Shift+F | `/float` (`/floating`) |
| Zoom the focused tile (split view) | Ctrl+Shift+Z | |
| Zoom in interface | Ctrl+= (Ctrl++, Ctrl+Shift+=) | |
| Zoom out interface | Ctrl+- | |
| Reset interface zoom | Ctrl+0 | |
| Keybindings and commands | Ctrl+Shift+H | `/help` |
| Settings | Ctrl+Shift+S | |
| Move the tile focus (split view) | Alt+arrow keys | |

*Set or cycle the model variant* without an argument switches to the next variant. Commands without a shortcut include `/detach` (`/background`, `/leave`), `/stash [name]`, `/stashed` (`/stash-groups`), and `/backend` (`/server`). The help dialog (Ctrl+Shift+H) lists the same keys.

## Settings

Open them with Ctrl+Shift+S or the settings button at the bottom of the sidebar.

- **Theme:** System, Light or Dark.
- **Language:** System, English or 简体中文. The conversation area, the dialogs, and locale-aware date/month formatting (such as history timestamps) follow the selected language.
- **Interface zoom:** `50%`–`400%` (`−` / `+` / *Reset* buttons, Command Palette, or `Ctrl+=` / `Ctrl+-` / `Ctrl+0` in `5%` steps, or type any percentage directly; `Cmd` on macOS). After changing zoom, restart `ref-gui` for native `QT_SCALE_FACTOR` sharpness.
- **Message window:** number of resident messages (`50` default, `50` step; `0` = unlimited / load all history).
- **Notifications:** the master switch and the three kinds described [above](#notifications).
- **Configuration:** *Reload configuration* and *Edit ref.json…* (see [Graphical editor and profiles](configuration.md#graphical-editor-and-profiles)).
- **Backend:** displays the active endpoint (or *Local (auto)* and masked token) and *Switch backend…* to switch endpoints temporarily, save a default (`backendUrl` / `backendToken`), or restore local discovery.

They are saved in `gui.json` in the state directory ([Files and directories](cli.md#files-and-directories)), together with `uiScale` (interface zoom factor), `messageWindowSize` (sliding message window size), whether the sidebar is shown, its width, section fold states, custom section heights (`sidebar.todoHeight` / `sidebar.runningHeight`), running session order (`sidebar.runningOrder`), saved backend endpoint (`backendUrl` / `backendToken` when set), floating ball position (`floatingBall` once moved), and the size of the window:

```json
{
  "theme": "system",
  "language": "system",
  "uiScale": 1,
  "messageWindowSize": 50,
  "notifications": { "enabled": true, "permission": true, "turnDone": true, "turnError": true },
  "sidebar": { "visible": true, "todoExpanded": true, "runningExpanded": true, "historyExpanded": true, "width": 264, "todoHeight": 0, "runningHeight": 0, "runningOrder": [] },
  "backendUrl": "wss://remote.example:7777/",
  "floatingBall": { "screenName": "DP-1", "x": 1840, "y": 980 }
}
```

`theme` is `system`, `light` or `dark`; `language` is `system`, `en` or `zh_CN`; `uiScale` is `0.5`–`4` (default `1`); `messageWindowSize` defaults to `50` (`0` = unlimited); `sidebar.todoHeight` and `sidebar.runningHeight` are `0` (automatic) or a height in pixels; `backendUrl` (`ws://` or `wss://`) and `backendToken` are omitted when using local automatic discovery, and `floatingBall` is written once the ball is moved. The file is written on every change (with mode 600 on Unix). If it cannot be read, it is renamed to `gui.json.bad`, the defaults are used, and the settings dialog and a message in the corner say so. Values that are wrong are ignored one by one and keep their defaults.

## Known limits

- Notifications on Windows and macOS have not been tested on those systems yet.
- On Wayland, whether a click on a notification brings the window to the front depends on the desktop: without an activation token the taskbar entry may only flash.
- Ctrl+Shift+U can be taken by the IBus Unicode input on Linux. If the key does not respond, turn that IBus key off, or use the *Undo* button under your message or `/undo`.
- **Input methods (IME):** On Linux, the package bundles `fcitx5-qt` alongside Qt's `ibus` and `compose` input context plugins, so `fcitx5` (`QT_IM_MODULE=fcitx`) and `IBus` work out of the box on both native Wayland and `xcb` (X11/XWayland). On native Wayland without `QT_IM_MODULE` set, Qt uses `zwp_text_input_v3`.
- **Wayland window icon:** Wayland compositors resolve window icons by desktop ID, so installing `ref-gui.desktop` and `ref.svg` (see [Installation](../README.md#installation)) is required for the window icon to appear.
- **Wayland floating ball:** Wayland compositors own global window coordinates and `startSystemMove()`, so `floatingBall` `x`/`y` persistence and inward screen-edge anchoring fall back to compositor placement on Linux Wayland.
- A bash call that exits with a non-zero code still shows as done in the card header; the exit code is in the open card.
- For tools the GUI has no special view for, the one-line summary lists the first three plain arguments in alphabetical order, where the terminal UI uses the order in the call.
- Tool arguments and output are shown as UTF-8 text.
- There is no `/editor` and no `/exit` command, and the GUI does not quit when the last session closes.

## Files and backend

The GUI uses the same instance files, configuration and session storage as `ref` ([Files and directories](cli.md#files-and-directories)), and the same environment variables.

## Building and developing

See [The GUI](development.md#the-gui) in the development guide.
