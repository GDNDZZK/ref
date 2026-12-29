**English** · [简体中文](web.zh-CN.md)

# Web UI

- [Starting](#starting)
- [Signing in](#signing-in)
- [Finding a running instance](#finding-a-running-instance)
- [Opening it to the network](#opening-it-to-the-network)
- [Using the page](#using-the-page)
- [Observer mode](#observer-mode)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Notifications](#notifications)
- [Settings](#settings)
- [Connection](#connection)
- [Known limits](#known-limits)
- [Developing the page](#developing-the-page)

`ref-web` serves the page, authenticates the browser and bridges its WebSocket to `ref-server`. Chat images use a separate same-origin HTTP route. Sessions, tools and permissions stay in the backend, so the same session can be open in the terminal and in a browser tab.

With no `--server`, `ref-web` resolves the backend on demand. A full-access browser can select a saved or temporary endpoint over the sealed control channel without starting a local `ref-server`. Otherwise, `ref-web` finds a running backend through the instance files or starts the `ref-server` next to it. That server exits when the last client disconnects; local auto mode keeps a lightweight connection to the server it uses.

## Starting

```bash
ref-web                       # serve on 127.0.0.1 (random port) and open the browser
ref-web ~/src/project         # new sessions start in this directory
ref-web --port 8080 --no-open # a fixed port, do not open the browser
```

Without `--port`, `ref-web` picks a random free port in 10000–65535. It keeps the port in `<state dir>/web/port` and tries it first the next time, so the address stays the same while that port is free; when it is taken, a new one is picked and kept. `--port N` uses that port, or stops with an error if another program is using it.

All options are listed in [Command line](cli.md#ref-web). Opening the page without `?session=<id>` shows the empty workspace (*No session open*) rather than creating a blank session automatically; the directory you pass sets the default directory for new sessions (without one, the directory `ref-web` was started in). The address `ref-web` prints carries it as `?dir=`; the address bar can also hold `?session=<id>` (open that session; if attaching fails, an error toast is shown without creating a session) and `?view=split` (the split view), and follows the session you switch to.

## Signing in

On start, `ref-web` prints both full-access and read-only addresses and opens the full-access address in the browser:

```
ref-web: full:      http://127.0.0.1:<port>/?dir=/home/you/src/project#key=…
ref-web: read-only: http://127.0.0.1:<port>/#key=…
```

When `--server` is used without `--observer-token`, observer mode is disabled and only the single full-access address is printed.

The key is in the part after `#` (the fragment), which browsers omit from HTTP requests. The page reads it, removes it from the address bar and signs in. There is no login cookie or HTTP login route.

**Image cookie.** After the backend approves a chat image, the sealed WebSocket returns link metadata, not image bytes. When needed, the page posts a one-time code to `/api/image/v1/<scope>/bind` to set a short-lived, path-limited cookie (`HttpOnly`, `SameSite=Strict`, 120 seconds, also `Secure` with native HTTPS). It contains neither the Web key nor a backend token. It can only collect approved images on that active connection, not sign in or request new approvals. Blocking cookies can prevent images from loading even though sign-in works.

Chats on the same connection share the binding. The page binds on first use and on manual *Retry*. Once about 80 seconds have elapsed since the last bind started, the next image approval also triggers a bind. If the bridge receives a valid bind before expiry, it keeps the cookie value and resets the lifetime to 120 seconds. At or after expiry it issues a new random value, even if you are still signed in. Image GETs and WebSocket heartbeats do not renew it.

**The key.** Without `--key`, the key is the login token: 64 hexadecimal characters, created on first start and kept in `<state dir>/web/login-token` (mode 600; on Unix a wider mode is corrected with a notice). If the file holds anything else, `ref-web` stops with *does not hold a valid login token*. `--key KEY`, or the environment variable `REF_WEB_KEY`, sets the key for one run instead. It needs at least 16 characters and is not written to disk; the token file is then neither read nor created. A key on the command line shows up in the process list and the shell history, whereas `REF_WEB_KEY` keeps it out of the process list. The default key is random and long, so prefer it.

**Observer key.** Without `--observer-key`, `ref-web` automatically creates and persists a random 64-hex read-only observer token in `<state dir>/web/observer-token` (mode 600; on Unix a wider mode is corrected with a notice), except when `--server` is used without `--observer-token` (in which case observer mode is disabled). Passing `--observer-key KEY` (or `REF_WEB_OBSERVER_KEY`, at least 16 characters, distinct from `--key`, not written to disk) overrides it for one run; the token file is then neither read nor created. On startup `ref-web` prints both `full:` and `read-only:` lines carrying `#key=<full-key>` and `#key=<observer-key>` respectively. When `--server` is given alongside `--observer-key`, also pass `--observer-token T` (`REF_WEB_OBSERVER_TOKEN`). Without `--server`, observer logins discover an already-running local `ref-server`'s `observer_token` without starting a new `ref-server` or keeping it alive, and ignore any saved explicit backend (`ref.backend.v1`).

**How the page signs in.** The WebSocket handshake never sends the key itself. On connection, `ref-web` sends a fresh random number and a salt. The page answers with its own random number and a proof made from the key. Both sides derive connection keys from the key and the two numbers. Subsequent WebSocket messages are encrypted and authenticated (XChaCha20-Poly1305); HTTP image requests and responses rely on transport security instead. A recorded handshake cannot be replayed to sign in again. The salt is 16 random bytes in `<state dir>/web/salt` (mode 600); it is not secret.

**Address forms.** The page takes the key from three forms of address:

| Form | Sent to the server? | Use |
|---|---|---|
| `#key=K` | No | what `ref-web` prints and opens |
| `?key=K` | Yes, in the request line | links that need the key in the query |
| `?token=K` | Yes | old Web key name **only without `?server=`**; old `/login?token=…&dir=…` bookmarks still work |

A key in the query string can be read in clear by anyone on the path when the page is served over plain `http://` on a network, by a reverse proxy and its access log (nginx logs the query string by default), and from the browser history until the page removes it. When the key came in the query of a plain `http://` page on another machine, the page shows a notice saying so. Every response has `Referrer-Policy: no-referrer`.

**What the browser keeps.** The page does not store the key. It stores the key stretched with scrypt, together with the salt, in `localStorage` under `ref.web.key`, for this address only (scheme, host and port). With it, each reload and reconnect signs in without asking. Anyone who can read the browser profile, or a script running in the page, can sign in with that value until the key changes. The page's Content-Security-Policy runs only the page's own script files, and model output is shown as text. Without `localStorage` (some private modes) the page keeps the value in memory and asks again after a reload.

**The key-entry page.** The page shows *Enter the key* with a password field and *Sign in* when it has no key, when its stored key was made with another salt, or when `ref-web` refuses the key. *Checking the key…* shows while the page stretches the key (up to a second on a phone). A wrong key gives *The key was not accepted.* The page does not reconnect by itself while it needs a key.

**Restarting and changing the key.** A restarted `ref-web` keeps its key, observer key and salt, so open pages reconnect and stay signed in. To change the key or observer key, stop `ref-web`, delete `<state dir>/web/login-token` or `<state dir>/web/observer-token` and start it again; with `--key` or `--observer-key`, start it with another key. Every browser using the replaced key then shows the key-entry page, and the new address `ref-web` prints signs in again. Deleting `<state dir>/web/salt` also makes every browser ask for the key again.

**Signing out.** When connected through `ref-web` with key authentication (non-direct mode), click **Sign out** (inside *Settings*, or at the top-right in observer mode) to clear the stored key from `localStorage` and return to the key-entry page.

## Finding a running instance

Each running `ref-web` writes a record to `<state dir>/web/instances/<pid>.json` (pid, port, host, tls, version and start time; no secret; mode 600) and removes it when it stops. Starting `ref-web` again looks at these records, newest first. If one of them belongs to a `ref-web` with the same key, it prints that instance's address (with the new `DIR` and the key; when the observer key also matches, it prints both `full:` and `read-only:` lines), and for a TLS instance its `certificate SHA-256` fingerprint first, opens the browser on the full-access address and exits with code 0. With `--port N`, only the instance on that port counts. The running instance keeps its own `--server`, `--mock`, `--host` and `--no-tls`; the options of the second start are not applied, and a notice says so. `ref-web` recognizes its own instance by an answer to `/api/ping` that is signed with a key derived from the key (and optionally an `observer_proof` derived from the observer key; over pinned TLS when the record says `tls: true`); `/api/ping` answers only callers on the same machine. Records of processes that no longer exist are deleted.

If no instance matches, a new one starts. With `--port N`, a `ref-web` with a different key in the records stops the start with *a ref-web with a different key is running on port N (pid P); stop it, or pass the same --key*. A port taken by another program (or by a `ref-web` of another state directory) gives *port N is in use by another program or by a ref-web with a different key*. Both exit with code 1. Two starts at the same moment can both start an instance; that does no harm.

## Opening it to the network

By default, `ref-web` listens on `127.0.0.1` only (plain `http://`, no certificate warning). `--host ADDR` listens on another address, for example `--host 0.0.0.0` for the local network, and **enables HTTPS by default** with a self-signed certificate kept in `<state dir>/web/tls/`. It prints a warning when you do.

- **First visit.** A browser does not know the self-signed certificate, so the first time you open the address (`https://…`) it warns you that the connection is not private (e.g. Chrome/Edge: *Your connection is not private* → *Advanced* → *Proceed*; Firefox: *Warning: Potential Security Risk Ahead* → *Advanced…* → *Accept the Risk and Continue*; Safari: *This Connection Is Not Private* → *Show Details* → *visit this website*). Before you continue, compare the fingerprint `ref-web` printed (`ref-web: certificate SHA-256 …`) with the one the browser shows for the certificate; if they are equal, continue. If the fingerprint differs, do not continue: someone else is answering on that address. Opening the page with `http://` on the TLS port redirects (`308`) to `https://` without path or query.
- **Addresses and certificate names.** The certificate covers `localhost`, `127.0.0.1`, `::1` and `--host` (for `0.0.0.0` or `::`, the machine's primary outbound IPv4 address if available). Open the address `ref-web` prints (`https://<address>:<port>/`); other addresses show a name mismatch next to the authority warning. Other hostnames are rejected: `ref-web` checks the `Host` header against the addresses it knows to prevent DNS rebinding. The certificate renews on start within 30 days of expiry or when `--host` adds a new name.
- **`--no-tls`.** On a non-loopback `--host` this explicitly serves plain HTTP. Only the WebSocket messages remain sealed. **Anyone on the path can see chat images, paths, binding codes and cookies, and may briefly replay requests.** An active attacker can replace images or scripts and steal credentials. Loopback HTTP also sends these in the clear locally; loopback is not authentication. Prefer verified HTTPS, or keep `ref-web` on loopback behind an SSH tunnel:

  ```bash
  # SSH tunnel: on the server run `ref-web --no-open --port 7480`
  ssh -L 7480:127.0.0.1:7480 server
  # then open http://127.0.0.1:7480/ on your machine
  ```

- **TLS termination.** The proxy sees images and its HTTP hop to `ref-web` is plaintext. Keep that hop private and block direct access. `ref-web` uses its own listener, not `Forwarded` or `X-Forwarded-Proto`, to determine TLS. Validate the external Host and Origin **before** rewriting them; never manufacture a valid Origin for arbitrary callers. Preserve cookies and cache validators, add `Secure` to image cookies on external HTTPS, disable proxy caching and keep query strings, image paths, cookies, headers and binding bodies out of logs (including error logs and tracing).

  Example for `https://ref.example.org` with `ref-web --no-open --port 7480` on loopback (nginx 1.19.3+):

  ```nginx
  # In http {}. Missing Origin stays absent; ref-web requires it for /ws and bind.
  map $http_origin $ref_origin {
      default                   "null";
      ""                        "";
      "https://ref.example.org" "http://127.0.0.1:7480";
  }

  # In the HTTPS server {} for ref.example.org
  location / {
      if ($http_host != "ref.example.org") { return 403; }
      if ($ref_origin = "null") { return 403; }
      access_log off;
      proxy_cache off;
      proxy_buffering off;
      proxy_cookie_flags ~^ref_img_ secure;
      proxy_pass http://127.0.0.1:7480;
      proxy_http_version 1.1;
      proxy_set_header Upgrade $http_upgrade;
      proxy_set_header Connection "upgrade";
      proxy_set_header Host 127.0.0.1:7480;
      proxy_set_header Origin $ref_origin;
  }
  ```

To use a backend elsewhere, pass `--server ws://host:port --token T` **only over a protected link**: page HTTPS does not encrypt this `ws://` hop (see [Running the backend on another machine](cli.md#running-the-backend-on-another-machine)). `--token` needs `--server`, and `--server` cannot be combined with `--mock`.

## Using the page

The page is the same interface as the [desktop GUI](gui.md). This section lists what it has and where it differs; the GUI page describes the conversation in more detail, and tool cards, permissions, images, undo and compaction look and work the same.

**The window**

- The sidebar on the left starts with the to-do list of the session on screen (in the split view, of the focused tile), "Todo done/total" with the items below it; the section is absent while that session has no list, and scrolls inside once it passes its height cap (a third of the sidebar by default). Below it come the running sessions, the history with a search box, and a footer with MCP server status, *Configuration (ref.json)*, *Reload configuration* and *Settings*. The *History* list is sorted by pinned status first and then `closed_at ?? updated_at` (closing sets `closed_at` without changing `updated_at`, and resuming clears it), uses fixed-height (`44 px`) virtual scrolling, and lazily fetches pages of 50 matching entries on demand as you scroll without a 200-entry cap; incremental `HistoryChanged` updates insert, update, or remove rows smoothly at the top without reloading cached pages, and freeze visible rows while scrolled away (updating only the count until you return to the top, when page 0 refreshes silently). Click a *Todo*, *Running*, or *History* header to collapse or expand that section, freeing its vertical space for the remaining expanded ones. Drag the horizontal divider between *Todo* and *Running* or between *Running* and *History* vertically to adjust section heights (double-click to reset to automatic sizing). The sidebar can be hidden (Alt+B) and resized on wide windows by dragging its right border (210–480 px; double-click to reset to 264 px); visibility, width, section fold states, and custom section heights are remembered. In a window narrower than 800 px the sidebar becomes a drawer over the content, and there is no split view.
- Both running sessions and history entries use the same unified title rule as the terminal UI and GUI: `title` (on one line), else peer `name`, else directory name, else session `id`. When a session has a non-empty peer `name` that differs from its displayed title, the second line appends it (for running rows, whenever the row is not showing an active status such as waiting, retrying, compacting, or error). Long-press (~280 ms) and drag a row vertically to reorder live sessions (auto-scrolling when needed); the custom order is saved in `localStorage` (`ref.settings` → `sidebarRunningOrder`), and unordered sessions follow after the custom order by creation time. The *Running* list is as tall as its rows and scrolls only when *History* would get fewer than three rows.
- *New session* creates a session in the page's default directory. Next to it, the **Stash** button shows the stashed group count (capped at `9+`) inside the icon when at least one group exists: left-clicking stashes all live sessions into a new group (or opens the Stash dialog when none are live), and right-clicking opens the Stash dialog directly (also via `/stash [name]` or `/stashed` / `/groups`). The two-column drag-and-drop *Stashed groups* dialog lists *Running* on the left and *Groups* on the right, supporting group creation, stashing all, inline rename, lock/unlock, member reordering/moving/copying, merging unlocked groups, dragging a member to Running to restore it (or outside both columns to remove it), and restoring a member or group as background live sessions. To start a session in another directory, use the folder button next to it, *New session in folder…* in the empty workspace, or the command palette; choosing a folder also updates the workspace's default directory for later sessions. The dialog asks for a path; Tab or a click completes subdirectories listed by the backend.
- The command palette (Ctrl+P, Cmd+P on macOS) runs any command. Commands without an argument run at once; choosing rename, change directory, export, variant or close live sessions opens its dedicated dialog directly, and pressing Esc while entering custom-command arguments returns to the command list. The `/` list in the input box shows the same commands, custom commands included.
- `/config` (`/configuration`, the sidebar footer button, or *Settings* → *Edit ref.json…*) opens the [profile editor](configuration.md#graphical-editor-and-profiles). The dropdown selects a file for editing; *Set active* activates it. In JSON mode a single line may appear indented for reading. *Edit original* opens the actual text. For a [subscription](configuration.md#remote-subscriptions), resetting one item or confirming *Reset all* changes only the draft. Save with Ctrl+S (Cmd+S) even if the text looks unchanged. Saving keeps the subscription; *Unlink* stops updates. `/reload` applies the active configuration, not a draft.
- Open *Switch backend* with `/backend` (`/server`), *Settings* → *Backend* → *Switch Backend…*, or *Switch Backend…* on the disconnected banner.
  - *Switch temporarily* uses the address and token for this page without changing the saved default. If the dialog shows a masked token for the same address, leaving the field blank keeps it. Choose *Clear token* to omit it.
  - *Save as default* stores the address and any token **in plaintext** in `localStorage` (`ref.backend.v1`), shared across same-origin tabs. **Signing out does not delete this entry.** Use *Restore default* to remove it, clear the temporary selection and return to the bridge default.
- The sessions dialog (Alt+L or `/sessions`) filters between *All*, *User-created*, and *By creator* of the selected row, and searches creator names and ids alongside session names and directories.
- Clicking the already-open session in *Running* (in single view), choosing *Move to background* from its context menu, or running `/detach` (`/background`, `/leave`) moves the session to the background without stopping it and returns to *No session open*. In split view (when no tile is zoomed), clicking the already-focused tile's row in *Running* deselects tile focus. Closing a working session asks for confirmation first; closing the last open session returns to *No session open* instead of starting a new one (and in split view, closing the held foreground session clears it without pulling a background tile out of the grid). There is no `/editor` and no `/exit`. `/compact` asks for no confirmation.
- When the backend is older than the page, a banner at the top offers *Restart backend*. The button is disabled while a session is running or waiting for permission. The restart stops the backend, the page reconnects, and `ref-web` starts the installed, newer one.
- After the backend stopped with sessions open (a crash, a power loss, `ref-server --stop`), a card under *Running* offers them back: *Restore 2 sessions from last time?*, up to five session names each tagged *Interrupted* (the stop cut its turn short) or *Idle* (*and N more* for the rest), and *Restore* / *Ignore* buttons; it stays visible while *Running* is folded. *Restore* loads all offered sessions—an interrupted one gets a reminder and starts a new turn; tool calls that were cut off show as cancelled and are not rerun (see [Sessions and the backend](usage.md#sessions-and-the-backend)). *Ignore* leaves them in history. Views that still show an offered session stay open until then; sending a prompt or shell line in one attaches the session first, which ends the offer everywhere and closes the other offered views. After a restore, a page with nothing open shows the session some frontend had in front when the backend stopped. Sessions that could not be restored are listed in an error message.
- Errors from sessions you are not looking at (and from any session in the split view) appear as a message in the top right corner, "name: first line of the error". At most four show at once, for 3.5 s (info), 6 s (warning) or 8 s (error); hovering pauses the timer, and a repeated message restarts the timer instead of stacking. The error of the session on screen is shown at the end of its conversation.
- Interface icons use animated multi-part SVGs matching the desktop GUI, and the theme toggle animates a sunrise/sunset morph with radial View Transition crossfades (honoring `prefers-reduced-motion: reduce`). UI chrome (buttons, headers, sidebar rows, status line, and dialogs) disables accidental text selection while conversation text and inputs remain selectable; *Settings* and *Configuration* dialogs adapt their layout for narrow/mobile portrait screens (≤ 680 px). Touch-draggable overlay scrollbars let you press and drag directly by finger across conversation history, sidebar lists, and dialog scrollers.

**Split view**

- Alt+W or the button at the top right shows one tile per live background session (sessions that no other client has open; the current foreground session stays hidden while split view is on and returns when you leave). Split view starts with no tile focused: click a tile or press Alt+arrow keys to focus it; click the focused tile again or the empty grid background to deselect. Commands act on the focused tile. Zoom a tile with Alt+Z or its button; the button then reads *Back to the split view*. Tiles for sessions spawned by another session show a `⟲ <root>` chip in the header and tint unfocused borders and status dots by their root task; user-created tiles stay unmarked. Tiles are ordered by task tree, so that a session and the ones it spawned read as one block: the tiles of one root task come together (closed ancestors included), the groups go by their oldest tile, and inside a group a parent comes before its children and siblings by creation time, with the sessions that have no tile counted too, so that the tiles spawned under a closed, current or elsewhere-open session stay together. The grid snakes—every other row runs right to left—so that a group is not cut at the end of a row. In the sidebar's *Running* list, split-view tiles show a left color bar using the root-task tint for spawned sub-sessions and muted grey for user-created sessions. A centered **creator filter capsule** (*All*, *User-created*, *By `<creator>` ×*, plus a creator menu) filters tiles by direct parent, and right-clicking a tile header also offers quick creator filtering and *Show all tiles*.
- Only the focused tile shows its input box. The other tiles fold it away, with the chips and the attachment strip, and keep the status line (state, elapsed time, context meter) and the queue of waiting messages. Draft text, attachments, shell mode and the cursor are kept, and the box unfolds with the cursor in it when the tile gets the focus. A zoomed tile shows its input box as usual.

**The conversation**

- Alt+R opens or folds all reasoning blocks, Alt+O all tool details; clicking a block's header changes only that block. The to-do list of a `todo` call cannot be folded. A card that waits for permission is always open (for `edit` and `write`, it shows a *Preview* diff above the buttons, computed when the request was asked).
- `edit` and `write` cards show the path, `+`/`-` counts, the first 8 diff rows (with `+N more`), and any edit warnings even when collapsed; expanding shows raw Input, the full diff, and Output. Finished `question` cards show a compact summary of the chosen answers when collapsed. Expanded `grep` and `find` cards show a single-row horizontally-scrollable query criteria bar (`QueryBox`, displaying copyable pattern and active filters while running, on zero matches, and with results); expanded `bash` cards show the configured `timeout` (clamped to `3600s`, `no timeout` for `0`, defaulting to `120s` while running or waiting) and `cwd` even before completion. Output of bash, read and grep shows 200 lines at most, with *Show N more lines*. A bash call that is still running shows its last 20 lines. Wide cards (560 px and more) also show the time a call took.
- Under a message: who wrote it, the time and the tokens; *Copy* (the message text) and, on your own messages, *Undo*. Alt+Y copies the last reply, Alt+U undoes the last prompt and puts it back in the input box.
- When a session opens, only the newest contiguous window of real messages is fetched (no skeleton placeholders). The window size is configurable under *Settings* → *Message window* (saved as `messageWindowSize` in `ref.settings`, default `50`, step `50`; `0` disables eviction and loads all history). Single page loads fetch `min(W, 1000)` messages (`100` when `W = 0`); scrolling near the top (~400 px) or bottom, or clicking *Load older messages* / *Load newer messages* / *Jump to latest*, loads adjacent pages without jumping the view, while `2×W` hysteresis eviction trims the opposite end once resident messages exceed `2×W` (exempting unfinished messages and releasing cached images for evicted messages). A right-side single-thumb scrubber uses a constant thumb height while scrolling and a strictly monotonic viewport-boundary message-coordinate progress formula (`0%` at the top, `100%` at the bottom) to eliminate jump-back jitter, showing a zero-request `N / total` preview tooltip while dragging and jumping on release (automatically retrying from the target sequence if backend byte-capping truncated the initial range). The latest compaction boundary (`last_compaction_seq`) is tracked persistently across pagination and eviction so pre-compaction messages stay dimmed.
- While the session has a to-do list, its status line (also in every split tile) shows the item being worked on, else the first pending one, and *done/total*, as the terminal UI does; cancelled items count in neither number. When everything is done it shows a tick and *done/total* in green. Clicking the status line's to-do area opens the whole list in a popover (Esc, a click elsewhere or another session closes it); the list updates while it is open. When a request is retrying, the status line renders a clickable retry icon button to retry immediately. Next to the context meter, a clickable `N / total` message position opens a jump popover (`−`/`+` stepper, *Top*, *Bottom*, and *Go*); on narrow screens the status line scrolls horizontally via mouse wheel or touch.
- Permission keys: with a request waiting on the focused session (in the split view, on the focused or zoomed tile only), Ctrl+Enter (Cmd+Enter on macOS) allows once, Ctrl+Shift+Enter (Cmd+Shift+Enter on macOS) allows for the session, and Esc denies (unless the input box first closes a completion list or leaves shell mode). There is no 350 ms delay and ordinary typing or plain Enter in the input box is unaffected; held keys do not repeat-answer. Open dialogs keep their keys. A request in another tile is answered with the buttons of its card, or after you focus that tile.
- Delayed tool calls: a tool card waiting out a delay shows a countdown, a *Run now* button, and a *Cancel* button. On the focused session, Ctrl+Enter (Cmd+Enter on macOS) skips the remaining countdown and runs it immediately, while Esc (outside the input box, or inside it when no list or shell mode is open) stops the turn before the tool runs.
- Images are shown as thumbnails; a click opens the picture large, Esc closes it. Markdown rendering supports CJK-friendly CommonMark emphasis (such as `**“...”**` adjacent to CJK punctuation). Fenced `mermaid` code blocks render natively as theme-matched SVG diagrams (all Mermaid 12.1.0 built-in charts via zero-dependency `pele`) displayed inside safe `<img>` data URLs, with a *Source*/*Diagram* toggle, graceful source fallback with an error banner on syntax errors, and click-to-zoom lightbox viewing. LaTeX math expressions render natively via lazy-loaded MathJax SVG output (inline `$...$` / `\(...\)` and display `$$...$$` / `\[...\]`) inside CSP-safe `<img>` data URLs with zero inline styles and no external requests; display math blocks use a borderless, transparent centered SVG presentation with a hover top-right *Source* / *Formula* toggle and *Copy* toolbar (falling back to a framed LaTeX source card while streaming, when toggled to *Source*, or on render errors). Links open only for HTTP, HTTPS and mailto. Except for attribute-free inline formatting tags and `<br>`, raw HTML stays text.
- **Images in replies.** Once an assistant message finishes successfully, visible Markdown images (`![alt](src)` or references) load automatically, including in tables, split panes and reopened history. Ordinary links, bare URLs, code, reasoning, tool output text and raw HTML images do not trigger previews. Click a thumbnail to zoom, drag or page through the loaded conversation's images and attachments. *Open link* follows a wrapping link separately; *Open original* opens the image URL in your browser. *Copy address* also works for local paths.
- **Where images come from.** Only `ref-server` fetches previews. Relative paths (including `../`) start at the session's working directory on the server. Absolute paths and `file:///` also refer to the server, not your browser's computer. The current agent's `read` permission applies **inside and outside** that directory. Unmatched rules default to Allow: anyone with full access to that session may see readable images outside the project. Use `read` rules to restrict sensitive files.
- **External requests.** Public HTTPS images and each redirect (including cross-domain CDNs) require `webfetch` Allow. Sites can track views using the server's outgoing IP, request time, path and query parameters. Restrict `webfetch` to limit this, including when reading history. Both permission settings also affect the matching tools; Ask and Deny block previews without prompting.
- Previews support JPEG, PNG, GIF and WebP up to 20 MiB each, subject to decoding limits. A download response containing an image can work; a sharing or login page cannot. Files may change and signed links may expire. Previews are not historical snapshots.
- **Chat image delivery.** For thumbnails and the lightbox, the browser loads attachments, tool images, injected goal snapshots and Markdown previews from `/api/image/v1/<scope>/<object>` on the page origin. The opaque path contains no source address, file hash, login key or backend token. Drafts, uploads and opening a goal file separately are different operations.
- **Separate approvals.** Each image slot in each chat needs its own `get_image` approval, even for the same URL. `ref-web` receives the bytes over the original backend connection and leases the snapshot for at most 30 seconds. GET neither rereads the source nor extends the lease. A displayed image can stay on screen. Reopening it or returning to a preview after expiry requires fresh approval, which may read a file or contact a website again. No new file or network permissions are granted. If approval or binding fails, the page does not fall back to cached images or WebSocket bytes.
- **Shared content, not access.** For user uploads verified in the server's attachment store, identical delivered bytes and MIME type get the same URL and ETag across chats on one authenticated connection to the same backend with the same role. Observer copies are re-encoded and kept separate from originals. Fresh approval yields the same address even beyond the bridge's 5-minute version index retention period. Reconnecting, signing in again or changing backend or role starts a new scope. Manual *Retry* requests fresh approval and binding, using a random URL and ETag only for that image on that attempt. The next ordinary approval uses the stable address again.
- Sending attachments and restoring input on undo or queue removal are separate from browser image delivery. **WebSocket encryption does not cover image GETs.** On plain HTTP, someone on the path can read or tamper with images and collection credentials. Use verified HTTPS. Even then the browser's private cache may keep plaintext images on disk.
- Messages arriving from another session (`peer` or `spawn`) are collapsed to their header line by default; expanding strips the protocol envelope lines and renders the full rich-text body (Markdown, LaTeX math, syntax-highlighted code, Mermaid diagrams, tables, and safe links). When the source session exists (resolved against live sessions, recent history, or on-demand backend lookup via `resolve_sessions`), only the quoted session name in the header acts as a clickable jump link, while clicking the icon, prefix, suffix, or header space toggles folding. Cross-session tool cards (`send_message`, `create_session`, `resume_session`, `read_session`, `close_session`, `message_status`) likewise render their quoted message or prompt with rich text and turn the target session label into a clickable link whenever that session exists in live or history (targets outside the recent 200-entry history cache are batch-resolved on demand via the backend) and the name is unambiguous. Clicking the link on either a `peer`/`spawn` message header or a cross-session tool card opens the target session and scrolls directly to the corresponding message or tool call.
- Messages carrying a goal injection snapshot (`goal_context`) show a compact, default-collapsed *Goal injected* pill (with image count when attached) below the user message or compaction divider without altering message or copied text. Expanding lazily parses `<session_goal>` into inline text, monospaced file headers (with omission badges and human-readable byte sizes when omitted), Markdown bodies, and image thumbnails (or an attached-image count hint when no image loader is available). Dynamically loaded subdirectory instruction messages (`instructions`) render as a dedicated default-collapsed *Loaded instructions* pill showing a shortened path summary; expanding parses `<instructions path="...">` sections into monospaced path headers, omission badges with byte sizes, and Markdown bodies.
- Cross-session headers, queued peer messages, and cross-session tool cards dynamically stay in sync with the target or source session's latest `title` as `SessionEvent::Info` updates arrive (applying the same `title` → `name` → directory → `id` label rule).

**Questions from the model**

When the model calls the `question` tool, the questions appear inside the card of that call, which opens for them. The card, the session's row in the sidebar and the status line say *Waiting for your answer* until you answer, and the session's tile header is highlighted as it is for a permission request.

- Each question has a short heading, the question and its options, each with a label and a description. The option the model recommends is preselected and marked *(default)*. A question with one choice and no other question answers at once: a click, a number key 1 to 9, or Enter on the highlighted row (the cursor starts on the default).
- With several questions, or a question that allows more than one choice, there is a tab per question and a last tab, *Confirm*. Picking in a single choice moves on to the next tab; a multiple choice has checkboxes, with the recommended options checked, and → or Tab goes on to the next tab. *Confirm* lists the answers and marks a question you left alone as *Unanswered*. *Submit* or Enter sends them; an unanswered question is sent as unanswered.
- When the model allows it, the last row is *Type your own answer*. Choosing it opens a text field: Enter accepts the text (an empty text does not count), Esc leaves the field. In a multiple choice the text is added to the checked options.
- *Dismiss* or Esc dismisses the questions; the model is told that you did not answer.
- Keys, as in the terminal UI and the GUI: ↑ and ↓ or k and j move the cursor (stopping at the first and last row); 1 to 9, Space, or Enter picks the row (or toggles its checkbox in a multiple-choice question); ←, →, Tab, and Shift+Tab switch tabs (when there are tabs); Enter on the *Confirm* tab submits; Esc dismisses. The keys wait 350 ms after a question appears (and again when focus moves to a tile that has one), other letters are not typed into the input box while a question waits, the text field keeps its own keys, and in the split view they act only on the focused or zoomed tile. A question in another tile is answered with the buttons and rows of its card, or after you focus that tile.
- When the question was answered in another window first, its card goes away without a message. An answer the backend refuses shows its message in the top right corner and the card stays.

**The input box**

| Key | Action |
|---|---|
| Enter | Send (or in `/cd`, `/export` and `!` shell mode, run the typed text unless a completion was explicitly selected with ↑/↓). On a standalone `/` completion list, Enter executes the selected command directly. While the session is busy the prompt waits in a queue; *Remove* takes it back. |
| Shift+Enter, Ctrl+J | New line. |
| Tab, Shift+Tab | Next or previous agent (outside shell mode). In `/`, `@` and `!` shell mode, Tab completes (without adding a trailing space on standalone slash commands, and drilling into subdirectories on paths). |
| Alt+T | Next model variant (Ctrl+T belongs to the browser). |
| Esc, Esc | Interrupt the running turn (the second press within 1.5 seconds). A first Esc closes an open list, leaves shell mode (keeping any typed text), or, when a tool call waits for its delay, stops the turn before the tool runs. |
| ↑, ↓ | Prompt history (filtered to `!` entries in shell mode): ↑ from an empty box or from the start of the text, and while browsing from the first line; ↓ from the last line while browsing. |
| Ctrl+C | Without a selection, empties the input box; with a selection it copies. |
| `!` at the start | Shell mode: the line runs as a shell command, with `!` history + `$PATH` binary completion for commands (including after `VAR=val` assignments and command wrappers such as `sudo`, `env`, `nice`, and `timeout`) and file/directory completion for arguments. Backspace on an empty box or Esc leaves it. |

- Paste an image or drop any file on the box (or paste `file://` URLs): supported images (PNG, JPEG, GIF or WebP, up to 20 MiB each) attach as `[Image N]` tokens, as in the terminal UI (click any attached thumbnail to preview it in the zoomable lightbox); other files insert their path at the caret (or filename when the browser withholds the path).
- `/` triggers command completion both at the start of the box and mid-text after whitespace, matches commands case-insensitively (including singular aliases `/model` and `/agent`, `/models <m>`, `/agents <a>`, `/variant <v|default>`, `/sessions <s>`, `/close-session <s…>`), and completes arguments for `/cd`, `/export`, `/models`, `/agents`, `/variant`, `/sessions` and `/close-session` (plus `@file` inside custom command arguments). Standalone commands (all built-ins except `/rename`) complete without a trailing space on Tab and run on Enter; unknown single-word `/foo` inputs are blocked with a warning toast and fuzzy suggestion instead of being sent as a prompt. `@` lists files under the session's directory and inserts `@path `.
- `/goal` (`/goals`) supports `show`, `text`, `add`, `files`, `remove`/`rm`, and `clear [text|files]`, with argument completion for subcommands (matching `rm` to `remove`), workspace file paths (quoting paths with spaces), currently bound goal files for `remove`, and `clear` scopes. Multi-token removal is atomic and matches by exact path, normalized path, unique path suffix, or unique basename.

## Observer mode

Signing into `ref-web` with the observer key enters **Observer mode** (read-only):

- The top bar shows the read-only badge (`Read-only`) on the left and **Sign out** on the right (in non-direct mode). Sidebar, input box, *Close* / *Undo* / permission / question action buttons, write shortcuts, slash commands, and notifications are hidden or disabled.
- The page locks into the split view of all live sessions (showing full headers—working directory, agent, model, title, status, todo—and scrollable transcript history for live sessions only). Clicking or zooming a tile opens a full-screen read-only view; pressing `Esc` (or clicking *Back to the split view*) returns to the split grid, and closing the zoomed session exits zoom automatically.
- Observer connections authenticate with the backend's `observer_token` (`readonly: true` in `Hello`), never auto-spawn a local `ref-server` or hold a keepalive connection, ignore saved explicit backends (`ref.backend.v1`), and are limited to live-session read-only RPCs (any write or history RPC returns `read_only`).
- Observers can still see existing attachments and ordinary links. Markdown images in replies do not trigger new file reads or downloads.

## Keyboard shortcuts

The shortcuts are Alt+letter, matched by the physical key, so they work with any keyboard layout. Browsers keep Ctrl+N, Ctrl+T and Ctrl+W for themselves, which is why the page does not use them. The letters are the same in the [GUI](gui.md#keyboard-shortcuts), which uses Ctrl+Shift instead of Alt.

| Command | Shortcut | `/` command |
|---|---|---|
| Command palette | Ctrl+P (Cmd+P on macOS) | |
| New session (same directory) | Alt+N | `/new` |
| Switch session (live and history) | Alt+L | `/sessions` |
| Switch model (this session only) | Alt+M | `/models` (`/model`) |
| Switch agent | Alt+A | `/agents` (`/agent`) |
| Set or cycle the model variant | Alt+T | `/variant` |
| Compact the conversation (no confirmation) | Alt+C | `/compact` |
| Undo last prompt | Alt+U | `/undo` |
| Close this session | Alt+K | `/close` |
| Export transcript as Markdown | Alt+X | `/export` |
| Copy last assistant message (raw text) | Alt+Y | `/copy` |
| Toggle expanded thinking | Alt+R | `/thinking` |
| Toggle expanded tool details | Alt+O | `/details` |
| Split view | Alt+W | `/watch` |
| Toggle sidebar | Alt+B | `/sidebar` |
| Zoom the focused tile (split view) | Alt+Z | |
| Keybindings and commands | Alt+H | `/help` |
| Settings | Alt+S | |
| Move the tile focus (split view) | Alt+arrow keys | |

*Set or cycle the model variant* without an argument switches to the next variant. Commands without a shortcut include `/detach` (`/background`, `/leave`), `/goal` (`/goals`), `/stash [name]`, `/stashed` (`/groups`), and `/backend` (`/server`). The help dialog (Alt+H) is generated from the command list, so it always shows the keys that work. While a dialog is open it keeps the keyboard; only Ctrl+P still opens and closes the palette. On macOS, Alt+arrow keys inside the input box still move the cursor by words.

## Notifications

The page can show a system notification when a session you are not looking at needs a tool permission, asks a question, finishes a turn, or ends a turn with an error. The session on screen never notifies. A click on the notification opens the session. The text is *Waiting for permission to use {tool}*, *Asks: {question}* (the first question), *Finished* or *Stopped with an error: {error}*.

- The browser has to allow it. A bar at the top of the page asks once (*Allow* or *Not now*; the answer to *Not now* is remembered in `localStorage`), and the settings have the same button.
- Browsers show notifications only on `localhost`, `127.0.0.1` and `https` pages. On a plain `http` address on the network, and when the browser blocks notifications, only the tab title and the tab icon show that something needs attention.
- The settings have a master switch and three kinds: a session waits for you (permission or question), a turn finished, a turn ended with an error. They are all on by default.

## Settings

Alt+S or the settings button in the sidebar opens them: the theme (System, Light or Dark), the language (System, English or 简体中文), the message window (`messageWindowSize`, default `50`, step `50`; `0` = unlimited / load all history), the notifications, *Configuration* (*Reload configuration* and *Edit ref.json…*, see [Configuration](configuration.md#graphical-editor-and-profiles)), *Backend* (*Switch Backend…*), and *Access key* (*Sign out*, when connected via `ref-web` with key auth). Preferences are saved in the browser (`localStorage`, key `ref.settings`, together with sidebar visibility, width, section fold states, custom section heights `sidebarTodoHeight` / `sidebarRunningHeight`, and running session order `sidebarRunningOrder`; saved backend endpoints use `ref.backend.v1`) and are shared between the tabs of that browser. A wrong value in the stored settings is replaced by its default; the others are kept. All UI transitions honor `prefers-reduced-motion: reduce`.

## Connection

- After Web sign-in on same-origin `/ws`, a sealed `connect_upstream` frame selects the CLI default, a saved backend (`ref.backend.v1`) or a temporary target. `ref-web` replies with `upstream_ready` or `upstream_error`. Only give full-access keys to people you trust to choose backends reachable from `ref-web`.
- **Signing in does not mean the backend is connected.** On `upstream_error`, check the address, connectivity from `ref-web` and the backend token. Do not substitute the Web key for that token. For an outdated bridge, upgrade `ref-web` and the backend and refresh the page rather than bypassing the bridge.
- **Temporary backend:** `?server=ws%3A%2F%2F127.0.0.1%3A9000&token=T#key=K` tells **`ref-web`**, not the browser, to connect after sign-in. Here `127.0.0.1:9000` is on the bridge host. `K` is the Web key (`?key=` also works); `T` belongs only to that backend. Unlike a dialog showing a masked token, a `?server=` link without `token` sends none, even for the same address. A Web observer ignores the temporary target and token and uses only the default observer connection. An upstream read-only role also restricts the page. Images still come from the page origin.
- Supply one absolute address, URL-encoded as a query value. The validator accepts `ws://` and `wss://`, but this bridge cannot connect to WSS and does not downgrade it. Protect `ws://` separately. No userinfo, fragment, embedded `token`, backslashes, whitespace or control characters; keep the token separate and free of `&`, `#`, whitespace and controls. Invalid or ambiguous selections stop startup rather than falling back. `dir` takes priority over `cwd`, otherwise the bridge supplies the directory.
- The temporary override lasts through reconnects on this page only. Switching backends or signing out clears it; refreshing the cleaned URL restores normal selection. The page removes temporary and sign-in parameters but keeps navigation such as `session` and `view`. **This cannot undo the first HTTP request.** Query tokens can reach proxy logs even with HTTPS.
- To keep the token out of the page URL and avoid saving it, enter it in *Switch backend* and choose *Switch temporarily*. **The upstream handshake is separate:** when a backend token is used, `ref-web` appends it to the WebSocket upgrade request's query string, even for a temporary switch. Protect that hop and keep query strings out of logs on both sides. Do not share credential-bearing URLs or open untrusted backend links.
- `ref-web` pings the WebSocket of every tab every 30 seconds. When a tab sends nothing at all (no answer to the ping and no other frame) for 60 seconds, or `ref-web` cannot send it a frame for 60 seconds because the browser does not read, the connection of that tab and its connection to the backend are closed. A laptop that sleeps or loses its network therefore leaves no stale session subscriptions in the backend.
- In `Auto` mode (without `--server`), `ref-web` maintains a lightweight keepalive connection to the local `ref-server` it uses for non-observer logins (attaching at startup if one is already running, or as soon as a full-access browser first connects to the local backend). This prevents an on-demand local `ref-server` from exiting prematurely when `ref-gui` closes or mobile/browser connections drop transiently; the keepalive connection closes automatically when `ref-web` exits and never respawns a backend stopped with `ref-server --stop`. Observer logins neither start a local `ref-server` nor hold a keepalive connection.
- When the connection is lost the page reconnects by itself and signs in again with the stored key (and the disconnected banner offers *Switch Backend…*). When `ref-web` refuses the key (close code 4401, for example after the key was changed), the page stops retrying and shows the key-entry page (see [Signing in](#signing-in)). While `ref-web` is not running, the page keeps trying.
- Other close codes of `ref-web`: 4400 for a malformed sign-in or a message that does not decrypt, 4408 when sign-in does not finish within 10 seconds. A 1011 can mean the backend connection failed or closed unexpectedly. The bridge may log only a generic error.

## Known limits

- Notifications need `localhost` or `https` (see above).
- Some browsers use Alt+←/→ for back and forward. Moving the tile focus with Alt+arrow keys has not been tested in every browser.
- Alt+letter keys can produce special characters on some keyboard layouts; the page matches the physical key and ignores the character.
- The prompt history and the settings are per browser and are not shared with the terminal UI or the GUI.
- Tool arguments and output are shown as UTF-8 text.
- **Private browser cache.** Stable upload URLs use `Cache-Control: private, max-age=604800, immutable` on `200` and `304`. A matching response stays fresh for **7 days**. Another approved chat can display it without an image GET, not even a `304`. This saves only the browser transfer. Freshness does not extend the lease or cookie, guarantee retention or set a deletion deadline.
- Legacy inline images, other unmarked images, tool and injected goal images, Markdown previews and manual retries use random URLs with `Cache-Control: private, no-cache, must-revalidate` on `200` and `304`. Storage is allowed but HTTP cache reuse requires revalidation. Binding responses and image errors use `no-store`.
- Both policies use an ETag and `Vary: Cookie`. Reuse requires the same browser cache partition, URL and **entire Cookie request header**. Renewal with the same value helps; a new value or a change to another matching cookie can cause a full download. On expiry or forced revalidation, the bridge checks the cookie and a live grant before a matching ETag can yield a bodyless `304`.
- **Revocation cannot erase local copies.** Revoking one chat's grant clears its link, but another live grant can still serve the shared URL. Once the last grant expires or is revoked, GETs reaching the bridge return `404` until fresh approval. The bridge revokes the connection's grants when it detects disconnection, including on switching or signing out. A fresh cache hit bypasses the bridge entirely: no cookie, lease or permission check there. A matching local copy may remain visible even after sign-out. The server cannot recall plaintext cache files, screenshots or bytes in flight or already displayed.
- **Cookies do not isolate ports or tabs.** Opaque paths and per-connection cookies are not a tenant boundary. A malicious same-origin script with another tab's image path could use the browser's automatic cookie or cache. Do not share those paths. Use separate browser profiles or dedicated hostnames for strong isolation.

What the key and its encryption do not protect against:

- **Someone who can change the page.** Over plain `http://` on a network (`--no-tls`, or an upstream leg without TLS), someone on the path can serve a modified page whose script reads the key as you type it, or the stored value. The encryption cannot prevent this, because the code that encrypts comes over the same connection. With `ref-web`'s own self-signed TLS, this holds unless you compared the SHA-256 fingerprint on the first visit (trust on first use). On a network you do not trust, use an SSH tunnel or a reverse proxy with a real certificate.
- **Traffic analysis.** The sizes and timing of messages are visible, and without TLS also the path, the `Host` header and the fact that `ref-web` is in use.
- **The endpoints.** Anyone who can read `ref-web`'s state directory or the browser's profile has the key. A key given with `--key` is visible in the process list and the shell history on that machine.
- **The backend leg.** Page HTTPS does not secure `ref-web` → `ref-server`. The URL validator accepts `wss://`, but the current bridge's outbound WebSocket client is built without TLS. It cannot establish WSS and does not downgrade to `ws://`. Remote `ws://` exposes tokens and images. Keep this hop local or protect it separately, for example with an [SSH tunnel](cli.md#running-the-backend-on-another-machine).
- **A key typed into someone else's page.**

## Developing the page

The page is in `web/` (Vue 3, TypeScript, Vite, pnpm). `ref-web` embeds the built files, so see [Development](development.md#building) for how to build. Run `pnpm install && pnpm build` in `web/` before building `ref-web` or running `cargo build`, `cargo test` or `cargo clippy` with `--workspace`; otherwise `build.rs` stops with an error.

```bash
cd web
pnpm install
pnpm dev                  # Vite dev server on 127.0.0.1:5173
```

Start `ref-web --no-open --port 7480` (or add `--mock`) first. `pnpm dev` proxies `/ws` and `/api`, including image binding and GET, to `http://127.0.0.1:7480` by default. Open `http://127.0.0.1:5173/#key=…` using the printed Web key. Use `127.0.0.1` consistently rather than switching to `localhost`; the stored sign-in belongs to the dev origin.

Set `REF_WEB_URL` for another `ref-web` address. Match the dev page and bridge schemes: an HTTP page may not accept a TLS bridge's `Secure` cookie. Do not strip `Secure`. The dev proxy accepts self-signed certificates; use it only on a trusted local setup.

Only in development, `VITE_REF_URL` connects the browser directly to `ref-server` without Web key authentication or WebSocket sealing. Bare `ref-server` has no same-origin chat image service. As with a bridge lacking `image_get_v1`, the page does not send `get_image` and prompts for an updated `ref-web`. Unset `VITE_REF_URL` and use `REF_WEB_URL` to see images. An explicit `?server=` always takes the authenticated bridge route instead; it never forwards the development credentials.
