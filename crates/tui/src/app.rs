//! App state, server-frame handling and actions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use ratatui::layout::Rect;
use ratatui::style::Color;
use ref_client::BackendTarget;
use ref_proto::{
    GoalUpdate, ImageData, Message, ModelRef, Part, ReleaseListPage, ReleaseSummary, Request,
    RestoreOffer, Role, ServerConfigInfo, ServerFrame, SessionEvent, SessionGoal, SessionInfo,
    SessionSnapshot, SessionStatus, StashGroup, UpdatePhase, UpdateStatusInfo,
};
use serde_json::Value;

use crate::net::{Client, NetEvent};
use crate::prefs::{BackendSource, TuiPrefs};
use crate::state::{
    DEFAULT_MESSAGE_WINDOW_SIZE, JumpProbeState, Queued, RANGE_DEBOUNCE, SessionView,
};
use crate::text;
pub use crate::ui::autocomplete::{AcKind, Autocomplete};
use crate::ui::autocomplete::{
    DirCache, DirKey, DirListing, ShellCompleteCache, ShellCompleteKey, ShellTokenPos,
    build_dir_items, build_shell_arg_items, has_drive_prefix, has_drive_root_prefix, is_bare_drive,
    last_arg_token, shell_token_context, split_dir_query,
};
use crate::ui::dialog::{
    BackendAction, BackendDialog, CreatorFilter, Dialog, HelpDialog, Item, Kind, ListDialog,
    OPEN_SETTLE,
};
use crate::ui::editor::{CommandSpan, Editor, History};
use crate::ui::permission::PermissionView;
use crate::ui::question::QuestionView;
use crate::ui::stash::{StashCommand, StashDialog};
use crate::ui::theme;
use crate::ui::toast::Toasts;
use crate::ui::{JumpTarget, ToolMatchKind};
use crate::util::{cmd, placeholder_info};

/// What to do at first connect.
#[derive(Debug, Clone, Default)]
pub struct InitPlan {
    pub session: Option<String>,
    pub continue_last: bool,
    pub watch: bool,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    pub prompt: Option<String>,
    pub goal: Option<GoalUpdate>,
}

/// Configuration for the next lazily-created session while `current == None`.
#[derive(Debug, Clone, Default)]
pub struct DraftConfig {
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    pub variant: Option<String>,
    pub goal: Option<SessionGoal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Chat,
    Watch,
}

/// What the backend answers to a reply for a question that is no longer open.
const NO_PENDING_QUESTION: &str = ref_proto::NO_PENDING_QUESTION;

#[derive(Debug)]
pub enum PostCreate {
    Prompt(String, Vec<ImageData>),
    Shell(String),
}

#[derive(Debug)]
struct PendingExpandBatch {
    sid: Option<String>,
    raw_text: String,
    images: Vec<ImageData>,
    spans: Vec<CommandSpan>,
    results: Vec<Option<String>>,
    remaining: usize,
    failed: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeKind {
    Prepend,
    Append,
    Jump {
        target_seq: Option<u64>,
        follow: bool,
        retried: bool,
    },
    JumpProbe,
}

#[derive(Debug)]
pub enum Pending {
    Config {
        toast_warnings: bool,
    },
    ReloadConfig,
    LiveList,
    Created {
        post: Option<PostCreate>,
    },
    Attach {
        sid: String,
        fg: bool,
    },
    HistoryDialog {
        creator: Option<String>,
        query: Option<String>,
        offset: usize,
        append: bool,
        generation: u64,
    },
    HistoryBg,
    SwitchSession {
        query: String,
    },
    Continue,
    /// `count`: messages removed (known when undoing from a given message). The response carries
    /// the undone prompt's text and images (messages here only hold image stubs).
    Undo {
        sid: String,
        count: Option<usize>,
    },
    /// Sequence range `[start_seq, end_seq)` requested for `sid` (view generation `generation`).
    MessagesRange {
        sid: String,
        generation: u64,
        start_seq: usize,
        #[cfg_attr(not(test), allow(dead_code))]
        end_seq: usize,
        kind: RangeKind,
    },
    /// A session was closed; refresh dialogs / history afterwards.
    Closed {
        name: String,
    },
    /// `/cd` on `sid`.
    Cwd {
        sid: String,
    },
    /// `/cd` validation when `current == None`.
    DraftCd,
    Expand {
        sid: Option<String>,
        images: Vec<ImageData>,
    },
    ExpandBatch {
        batch_id: u64,
        index: usize,
    },
    Files {
        query: String,
    },
    Dirs {
        key: DirKey,
    },
    Binaries {
        query: String,
    },
    ShellComplete {
        cwd: String,
        line: String,
    },
    /// Generic: toast `ok` on success (if non-empty); errors always toast.
    Simple {
        ok: String,
    },
    Export,
    /// Toast the resulting variant.
    Variant,
    /// Show the `{text}` result in a text dialog.
    Text {
        title: String,
    },
    /// A prompt; on failure its text goes back into the (empty) editor so it isn't lost.
    /// `key`: its `Queued` entry when it was shown as queued.
    Prompt {
        sid: String,
        text: String,
        images: Vec<ImageData>,
        key: Option<u64>,
    },
    /// `RemoveQueued` for the `Queued` entry `key`.
    Unqueue {
        sid: String,
        key: u64,
    },
    /// `McpStatus`; errors (older backend) fall back to the `GetConfig` status lines.
    Mcp,
    /// `GetConfig` used only to refresh MCP status lines (fallback polling).
    ConfigMcp,
    /// `PermissionReply`: drops stale-request errors silently.
    Permission,
    /// `QuestionReply`: closes the dialog, or shows why the answers were refused.
    Question {
        sid: String,
        call_id: String,
    },
    /// `RetryNow` response.
    RetryNow,
    /// `RunToolNow` response.
    RunToolNow,
    /// Stash group list / mutation response carrying `{ groups }`.
    Groups {
        ok: Option<String>,
    },
    StashAll,
    CreateGroup,
    RestoreGroup,
    RestoreGroupMember,
    /// `ListHistory` triggered by `/pin <query>` when history was not yet loaded.
    PinSession {
        query: String,
    },
    /// `SetPinned` response carrying `{ session }`.
    SetPinned,
    /// `SetGoal` response carrying `{ session }`.
    SetGoal,
    /// `ResolveSessions` batch query for cross-session references outside `live` and `history_list`.
    ResolveSessions {
        queries: Vec<String>,
        generation: u64,
    },
    /// `GetUpdateStatus` or `CheckUpdate` response (`{ status, catalog? }`).
    UpdateStatus {
        verbose: bool,
    },
    /// `GetReleaseNotes` response (`ReleaseSummary`) for `/update notes <tag>` or catalog selection.
    ReleaseNotes {
        tag: String,
        return_to_releases: bool,
        generation: u64,
    },
    /// `ListReleases` response for the interactive `/update notes` catalog dialog.
    ReleasesCatalog {
        generation: u64,
    },
    /// Background full-catalog `ListReleases` fetch for `/update notes|apply <tag>` autocomplete.
    ReleasesCache {
        include_prerelease: bool,
        generation: u64,
    },
    /// `ApplyUpdate` response (`{ status }`).
    ApplyUpdate,
    /// `AckUpdated` response (`{ status }`).
    AckUpdated,
    /// `AnswerRestore` response (`{ restored_ids, failed }`).
    AnswerRestore,
}

/// Error from a `ServerFrame::Response` with `ok: false`.
#[derive(Debug, Clone)]
struct ReplyError {
    message: String,
    code: Option<String>,
}

impl std::fmt::Display for ReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<&str> for ReplyError {
    fn from(message: &str) -> Self {
        Self {
            message: message.to_string(),
            code: None,
        }
    }
}

#[derive(Default)]
pub struct Watch {
    pub focus: Option<String>,
    pub page: usize,
    pub pages: usize,
    pub inputs: HashMap<String, Editor>,
    pub shell_modes: HashSet<String>,
    pub drag_tile: Option<String>,
    /// Tiles at last draw.
    pub tiles: Vec<(String, Rect)>,
    /// Direct-parent filter (`All` / `UserCreated` / `ByCreator`).
    pub filter: CreatorFilter,
    /// Remembered direct parent `(id, name)` when cycling `All -> UserCreated -> ByCreator`.
    pending_parent: Option<(String, String)>,
    /// Clickable rect of the filter pill in the watch status line.
    pub filter_pill_rect: Option<Rect>,
    /// Active scrollbar drag tile session id in watch mode.
    pub scrub_tile: Option<String>,
    /// Zoomed session id in observer mode.
    pub zoom: Option<String>,
    /// WatchAll state last sent to the server.
    subscribed: bool,
}
#[derive(Clone)]
pub struct Cmd {
    pub name: &'static str,
    aliases: &'static [&'static str],
    pub desc: &'static str,
    pub key: &'static str,
    pub requires_args: bool,
}

pub const COMMANDS: &[Cmd] = &[
    Cmd {
        name: cmd::NEW,
        aliases: &["clear"],
        desc: "New session",
        key: "ctrl+x n",
        requires_args: false,
    },
    Cmd {
        name: cmd::SESSIONS,
        aliases: &["resume", "continue"],
        desc: "Switch session (live + history)",
        key: "ctrl+x l",
        requires_args: false,
    },
    Cmd {
        name: cmd::MODELS,
        aliases: &["model"],
        desc: "Switch model (this session only)",
        key: "ctrl+x m",
        requires_args: false,
    },
    Cmd {
        name: cmd::AGENTS,
        aliases: &["agent"],
        desc: "Switch agent",
        key: "ctrl+x a",
        requires_args: false,
    },
    Cmd {
        name: cmd::VARIANT,
        aliases: &["variants", "effort"],
        desc: "Set or cycle model variant",
        key: "ctrl+t",
        requires_args: false,
    },
    Cmd {
        name: cmd::COMPACT,
        aliases: &["summarize"],
        desc: "Compact the conversation",
        key: "ctrl+x c",
        requires_args: false,
    },
    Cmd {
        name: cmd::UNDO,
        aliases: &[],
        desc: "Undo last prompt",
        key: "ctrl+x u",
        requires_args: false,
    },
    Cmd {
        name: cmd::RENAME,
        aliases: &[],
        desc: "Rename the session",
        key: "",
        requires_args: true,
    },
    Cmd {
        name: cmd::PIN,
        aliases: &[],
        desc: "Pin or unpin session (current, or by name / id)",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::GOAL,
        aliases: &["goals"],
        desc: "Show or edit session goal (/goal [text|add|files|remove|clear])",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::CD,
        aliases: &["cwd"],
        desc: "Change working directory",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::DETACH,
        aliases: &["background", "leave"],
        desc: "Detach from current session",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::RETRY,
        aliases: &[],
        desc: "Retry immediately (skip backoff)",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::STASH,
        aliases: &[],
        desc: "Stash all live sessions into a group",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::STASHED,
        aliases: &["groups", "stash-groups"],
        desc: "Manage stashed session groups",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::RESTORE,
        aliases: &[],
        desc: "Restore the sessions open when the backend stopped (/restore ignore to dismiss)",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::BACKEND,
        aliases: &["server"],
        desc: "Switch backend connection",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::CLOSE,
        aliases: &[],
        desc: "Close this session",
        key: "ctrl+x k",
        requires_args: false,
    },
    Cmd {
        name: cmd::CLOSE_SESSION,
        aliases: &["kill"],
        desc: "Close live sessions (picker, or by name / id)",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::PEERS,
        aliases: &["list-agents"],
        desc: "List other live sessions you can message",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::PEERNAME,
        aliases: &[cmd::PEERS_NAME],
        desc: "Show or set this session's peer name",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::PEERS_INBOX,
        aliases: &[],
        desc: "Messages received from other sessions",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::PEERS_OUTBOX,
        aliases: &[],
        desc: "Messages sent to other sessions and their status",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::EXPORT,
        aliases: &[],
        desc: "Export transcript as markdown",
        key: "ctrl+x x",
        requires_args: false,
    },
    Cmd {
        name: cmd::COPY,
        aliases: &[],
        desc: "Copy last assistant message (raw)",
        key: "ctrl+x y",
        requires_args: false,
    },
    Cmd {
        name: cmd::THINKING,
        aliases: &[],
        desc: "Toggle expanded thinking",
        key: "ctrl+x t",
        requires_args: false,
    },
    Cmd {
        name: cmd::DETAILS,
        aliases: &[],
        desc: "Toggle expanded tool details",
        key: "ctrl+x d",
        requires_args: false,
    },
    Cmd {
        name: cmd::WATCH,
        aliases: &["split"],
        desc: "Split view of background sessions",
        key: "ctrl+x w",
        requires_args: false,
    },
    Cmd {
        name: cmd::SIDEBAR,
        aliases: &[],
        desc: "Toggle sidebar",
        key: "ctrl+x b",
        requires_args: false,
    },
    Cmd {
        name: cmd::MCP,
        aliases: &["mcps"],
        desc: "MCP servers: status, errors and tools",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::RELOAD,
        aliases: &["reload-config"],
        desc: "Reload configuration",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::UPDATE,
        aliases: &[],
        desc: "Check, view notes, or apply updates (/update [check|notes [tag]|apply [tag]])",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::JUMP,
        aliases: &["j", "goto"],
        desc: "Jump to message #N (/jump <N|first|last>)",
        key: "",
        requires_args: true,
    },
    Cmd {
        name: cmd::WINDOW,
        aliases: &[],
        desc: "Set resident message window (/window [N|reset], 0 = unlimited)",
        key: "",
        requires_args: false,
    },
    Cmd {
        name: cmd::EDITOR,
        aliases: &[],
        desc: "Compose prompt in $EDITOR",
        key: "ctrl+x e",
        requires_args: false,
    },
    Cmd {
        name: cmd::HELP,
        aliases: &[],
        desc: "Keybindings and commands",
        key: "ctrl+x h",
        requires_args: false,
    },
    Cmd {
        name: cmd::EXIT,
        aliases: &["quit", "q"],
        desc: "Exit",
        key: "ctrl+x q",
        requires_args: false,
    },
];

pub fn find_cmd(name: &str) -> Option<&'static Cmd> {
    COMMANDS.iter().find(|c| {
        c.name.eq_ignore_ascii_case(name) || c.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
    })
}

fn find_custom_cmd<'a>(
    cfg: Option<&'a ServerConfigInfo>,
    name: &str,
) -> Option<&'a ref_proto::CommandInfo> {
    cfg?.commands
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(name))
}

struct FilteredHistoryCache {
    creator: Option<String>,
    query: Option<String>,
    sessions: Vec<SessionInfo>,
    total: usize,
}

struct ReleasesBrowserState {
    releases: Vec<ReleaseSummary>,
    include_prerelease: bool,
    loading: bool,
    generation: u64,
    saved_filter: String,
    saved_selected_tag: Option<String>,
}

/// One session an `AnswerRestore` reply lists as not restored.
#[derive(serde::Deserialize)]
struct RestoreFailure {
    name: String,
    error: String,
}

pub struct App {
    pub client: Client,
    pub cwd: String,
    next_id: u64,
    pub pending: HashMap<u64, Pending>,
    pub config: Option<ServerConfigInfo>,
    pub views: HashMap<String, SessionView>,
    pub current: Option<String>,
    pub live: Vec<SessionInfo>,
    pub history_list: Vec<SessionInfo>,
    pub mode: Mode,
    pub editor: Editor,
    pub history: History,
    history_warned: bool,
    pub dialog: Option<Dialog>,
    pub perm: Option<PermissionView>,
    pub question: Option<QuestionView>,
    pub toasts: Toasts,
    pub details: bool,
    pub thinking: bool,
    pub start: Instant,
    pub leader: Option<Instant>,
    pub esc_armed: Option<Instant>,
    pub ctrlc_armed: Option<Instant>,
    /// Status-line hint: (text, colour, expires at).
    pub hint: Option<(String, Color, Instant)>,
    /// Pending "press again" confirmation to close a session: (session id, armed at).
    close_armed: Option<(String, Instant)>,
    /// Pending "click again" confirmation to undo from a message of a busy session.
    undo_armed: Option<(String, Instant)>,
    /// Terminal title last sent (main loop only sends changes).
    pub last_title: Option<String>,
    pub connected: bool,
    pub ever_connected: bool,
    pub net_status: Option<String>,
    pub refused: Option<String>,
    pub backend_too_old: Option<u32>,
    pub quit: bool,
    pub ac: Option<Autocomplete>,
    pub watch: Watch,
    pub sidebar: bool,
    pub draft: DraftConfig,
    init: Option<InitPlan>,
    pub shell_mode: bool,
    pub run_editor: bool,
    pub dirty: bool,
    pub last_click: Option<(Instant, u16, u16, u8)>,
    pub last_mouse_pos: Option<(u16, u16)>,
    /// Session id whose transcript holds the active selection.
    pub sel_owner: Option<String>,
    files_inflight: bool,
    files_want: Option<String>,
    /// Debounced `@` file query: (fire at, query).
    pub files_due: Option<(Instant, String)>,
    dir_cache: DirCache,
    pub(crate) dirs_inflight: HashSet<(String, String, bool)>,
    bin_cache: HashMap<String, Vec<String>>,
    bins_inflight: HashSet<String>,
    shell_complete_cache: ShellCompleteCache,
    shell_complete_inflight: HashSet<(String, String)>,
    /// Debounced `CompleteShell` query: `(fire_at, cwd, line)`.
    pub shell_complete_due: Option<(Instant, String, String)>,
    shell_complete_errors: HashSet<(String, String)>,
    history_loaded: bool,
    history_inflight: bool,
    history_page_inflight: bool,
    /// Cached cross-session query resolutions (`query -> Some(session_id) | None`).
    pub(crate) resolved_sessions: HashMap<String, Option<String>>,
    /// Queries currently in flight via `Request::ResolveSessions`.
    resolving_sessions: HashSet<String>,
    /// Generation counter for invalidating stale `ResolveSessions` responses.
    resolve_sessions_gen: u64,
    /// Backend returned an unsupported/unknown error for `ResolveSessions`; stop retrying until reconnect.
    resolve_sessions_unsupported: bool,
    history_dialog_gen: u64,
    /// Latest `ListHistory` (`exclude_live: Some(true)`) page state for the open `Kind::Sessions` dialog:
    /// `(creator, query, sessions, total)`. Kept isolated from `history_list` so dialog pagination
    /// never shrinks the background cache or mixes `total` definitions.
    history_filtered: Option<FilteredHistoryCache>,
    /// Debounced `Kind::Sessions` filter query deadline.
    pub sessions_due: Option<Instant>,
    /// Sessions we've asked to attach (watch) and are waiting on.
    attaching: HashSet<String>,
    pub screen: Rect,
    /// Sidebar live-session rows at last draw: (y, session id).
    pub sidebar_rows: Vec<(u16, String)>,
    pub sidebar_rect: Rect,
    /// Sidebar scroll offset (rows) and its maximum at last draw.
    pub sidebar_scroll: usize,
    pub sidebar_max_scroll: usize,
    /// Full terminal repaint requested (ctrl+l).
    pub force_clear: bool,
    /// Command waiting for config / session snapshot: (target_sid, name, args, requested at).
    deferred: Option<(Option<String>, String, String, Instant)>,
    expand_batches: HashMap<u64, PendingExpandBatch>,
    /// Autocomplete dismissed with esc until the next edit.
    pub suppress_ac: bool,
    shell_tab_requested: bool,
    /// MCP servers (sorted by name).
    pub mcp: Vec<crate::ui::mcp::McpEntry>,
    /// An MCP status answer (or fallback) has arrived since connecting.
    pub mcp_loaded: bool,
    /// The backend answered `McpStatus` with an error: use `GetConfig` status lines instead.
    pub mcp_fallback: bool,
    mcp_inflight: bool,
    /// Next status poll while some server is still connecting.
    pub mcp_poll_at: Option<Instant>,
    /// Sidebar MCP rows at last draw: (y, server name).
    pub sidebar_mcp_rows: Vec<(u16, String)>,
    /// Sidebar visibility at the last housekeeping pass (refresh MCP when it appears).
    sidebar_was_shown: bool,
    /// Stash groups synced from the server.
    pub groups: Vec<StashGroup>,
    pub groups_loaded: bool,
    /// Active backend target and how it was selected.
    pub backend_target: BackendTarget,
    pub backend_source: BackendSource,
    /// Clickable `"Switch Backend..."` regions on banners / connect screen.
    pub switch_backend_rects: Vec<Rect>,
    /// Clickable `"42/186"` message position region in the status bar.
    pub status_jump_rect: Option<Rect>,
    /// Clickable update hint (`"↑ <tag>"` / `"↓ ..."`) region in the status bar.
    pub status_update_rect: Option<Rect>,
    /// Client-side resident message window size (`0` = unlimited / no eviction).
    pub message_window_size: usize,
    /// Optional override path for `tui.json` (used in unit tests).
    pub prefs_path: Option<std::path::PathBuf>,
    /// Latest update status reported by the backend.
    pub update_status: Option<UpdateStatusInfo>,
    /// Set when `ServerFrame::UpdateApplying` arrives so `main.rs` can reload or exit cleanly.
    pub pending_update_relaunch: Option<(String, String, bool)>,
    /// Cached full release catalog for `/update notes|apply <tag>` autocomplete and `Kind::Releases`.
    pub(crate) releases_cache: Vec<ReleaseSummary>,
    releases_cache_loaded: bool,
    releases_cache_inflight: bool,
    releases_cache_failed: bool,
    pub(crate) releases_cache_include_prerelease: Option<bool>,
    releases_cache_gen: u64,
    /// State of the interactive `/update notes` catalog browser (`Kind::Releases`).
    releases_browser: Option<ReleasesBrowserState>,
    releases_browser_gen: u64,
    /// Generation counter for invalidating stale `GetReleaseNotes` responses.
    release_notes_gen: u64,
    /// Connected with a read-only observer token (`Hello.readonly == true`).
    pub readonly: bool,
    /// Sessions the backend offers to restore; `None` once answered or dropped.
    pub restore_offer: Option<RestoreOffer>,
    /// Views that wait before re-attaching after a reconnection: (session id, foreground).
    /// The session list settles them, except for offered sessions, which wait for the answer.
    restore_deferred: Vec<(String, bool)>,
    /// Clickable `[Restore]` / `[Ignore]` regions of the restore line at last draw.
    pub restore_rects: Option<(Rect, Rect)>,
}
/// Poll interval for MCP status while any server is connecting.
const MCP_POLL: Duration = Duration::from_secs(5);
/// Redraw interval while something animates (spinners, pulsing dots).
const TICK: Duration = Duration::from_millis(80);
/// Redraw interval during fast animations (scrolling, toasts sliding, dialogs opening).
const FAST_FRAME: Duration = Duration::from_millis(16);
/// Poll interval while a deferred command waits for its data.
const DEFERRED_POLL: Duration = Duration::from_millis(50);
/// Shortest wait before a timer deadline is re-checked.
const MIN_DEADLINE_WAIT: Duration = Duration::from_millis(5);
/// Redraw interval while only a timer (hint, leader, armed key) is pending.
const IDLE_TIMER_FRAME: Duration = Duration::from_millis(250);
/// How long a command waits for the backend data it needs before it is dropped.
const DEFERRED_COMMAND_TTL: Duration = Duration::from_secs(10);
/// How long the leader key (ctrl+x) waits for its second key.
const LEADER_TIMEOUT: Duration = Duration::from_secs(2);
/// "Press again" window of the armed keys (esc to interrupt, ctrl+c to exit).
pub const ARMED_KEY_TIMEOUT: Duration = Duration::from_millis(1500);
/// Toast when an action needs the backend while it is unreachable.
const NOT_CONNECTED: &str = "Not connected to the backend";
/// Marks the selected row of a dialog.
const SELECTED_GLYPH: &str = "●";
/// Row-key prefixes of the dialogs: a live session, a history session, a server command.
const LIVE_KEY_PREFIX: &str = "live:";
const HISTORY_KEY_PREFIX: &str = "hist:";
const SERVER_COMMAND_KEY_PREFIX: &str = "srv:";
/// How long a hint stays in the footer.
const HINT_DURATION: Duration = Duration::from_millis(1500);
/// How long the second press of close / undo confirmation is accepted.
const CONFIRM_WINDOW: Duration = Duration::from_secs(4);
/// Debounce before an `@` file query is sent.
const FILE_QUERY_DEBOUNCE: Duration = Duration::from_millis(80);
/// Debounce before a `CompleteShell` query is sent while typing.
const SHELL_COMPLETE_DEBOUNCE: Duration = Duration::from_millis(60);
/// Debounce before a `Kind::Sessions` filter query requests filtered history.
const HISTORY_QUERY_DEBOUNCE: Duration = Duration::from_millis(80);
/// `ListHistory.creator` value meaning "sessions without a creator (user-created)".
const CREATOR_USER: &str = "user";
/// Rows of one history background prefetch request.
const HISTORY_LIST_LIMIT: usize = 200;
/// Rows of one `/sessions` dialog history page request.
const HISTORY_PAGE_SIZE: usize = 50;
/// Trigger next-page prefetch when cursor is within this many rows of the end.
const HISTORY_PREFETCH_THRESHOLD: usize = 10;
const FILE_QUERY_LIMIT: usize = 20;
/// Max queries sent in one `Request::ResolveSessions` RPC batch.
const RESOLVE_SESSIONS_BATCH_SIZE: usize = 100;
const MAX_COMPLETIONS: usize = 50;
const SHELL_HISTORY_MAX: usize = 5;
/// Slash-command typo thresholds: words of at least `TYPO_LONG_WORD_CHARS` allow edit distance 2.
const TYPO_LONG_WORD_CHARS: usize = 4;
const TYPO_MAX_DIST_SHORT: usize = 1;
const TYPO_MAX_DIST_LONG: usize = 2;
const TOAST_ERROR_MAX_CHARS: usize = 200;
const TITLE_MAX_CHARS: usize = 80;
/// Extra score of a canonical command name over its aliases.
const CANONICAL_NAME_SCORE_BONUS: i64 = 5;
/// Letters of a logo line printed in the primary colour; the rest is muted.
pub(crate) const LOGO_PRIMARY_CHARS: usize = 10;
const EPILOGUE_LABEL_WIDTH: usize = 10;
const RELEASES_LOADING_KEY: &str = "__loading__";
const RELEASES_HINT: &str = "enter view · tab prerelease · esc close";
const RELEASE_NOTES_BACK_HINT: &str = "↑↓ scroll · esc back to releases";
const RELEASE_NOTES_CLOSE_HINT: &str = "↑↓ scroll · esc close";
const UPDATE_AC_TITLE: &str = " update ";
const GOAL_AC_TITLE: &str = " goal ";
const GOAL_FILES_AC_TITLE: &str = " goal files ";
const GOAL_REMOVE_AC_TITLE: &str = " goal remove ";
const GOAL_CLEAR_AC_TITLE: &str = " goal clear ";

pub(crate) fn load_prompt_history_from(
    dir: Result<std::path::PathBuf, String>,
    toasts: &mut Toasts,
) -> History {
    match dir {
        Ok(d) => {
            let path = d.join("prompt-history.jsonl");
            match History::load(path.clone()) {
                Ok(h) => h,
                Err(e) => {
                    toasts.warn(format!("Cannot load prompt history: {e}"));
                    History::with_path(path)
                }
            }
        }
        Err(e) => {
            toasts.warn(format!("Cannot locate state dir for prompt history: {e}"));
            History::default()
        }
    }
}

impl App {
    pub fn new(client: Client, cwd: String, init: InitPlan) -> Self {
        #[cfg(test)]
        let (toasts, history) = (Toasts::default(), History::default());
        #[cfg(not(test))]
        let (toasts, history) = {
            let mut toasts = Toasts::default();
            let history = load_prompt_history_from(ref_proto::state_dir(), &mut toasts);
            (toasts, history)
        };
        let mode = if init.watch { Mode::Watch } else { Mode::Chat };
        let draft_goal = if init.session.is_none() && !init.continue_last && !init.watch {
            init.goal.as_ref().and_then(|u| {
                let g = SessionGoal {
                    text: u.text.clone().unwrap_or_default().trim().to_string(),
                    files: u.files.clone().unwrap_or_default(),
                };
                (!g.is_empty()).then_some(g)
            })
        } else {
            None
        };
        let draft = DraftConfig {
            agent: init.agent.clone(),
            variant: init.model.as_ref().and_then(|m| m.variant.clone()),
            model: init.model.clone(),
            goal: draft_goal,
        };
        App {
            client,
            cwd,
            next_id: 1,
            pending: HashMap::new(),
            config: None,
            views: HashMap::new(),
            current: None,
            live: Vec::new(),
            history_list: Vec::new(),
            mode,
            editor: Editor::default(),
            history,
            history_warned: false,
            dialog: None,
            perm: None,
            question: None,
            details: false,
            toasts,
            thinking: false,
            start: Instant::now(),
            leader: None,
            esc_armed: None,
            ctrlc_armed: None,
            hint: None,
            close_armed: None,
            undo_armed: None,
            last_title: None,
            connected: false,
            ever_connected: false,
            net_status: None,
            refused: None,
            backend_too_old: None,
            quit: false,
            ac: None,
            watch: Watch::default(),
            sidebar: true,
            draft,
            init: Some(init),
            shell_mode: false,
            run_editor: false,
            dirty: true,
            last_click: None,
            last_mouse_pos: None,
            sel_owner: None,
            files_inflight: false,
            files_want: None,
            files_due: None,
            dir_cache: DirCache::default(),
            dirs_inflight: HashSet::new(),
            bin_cache: HashMap::new(),
            bins_inflight: HashSet::new(),
            shell_complete_cache: ShellCompleteCache::default(),
            shell_complete_inflight: HashSet::new(),
            shell_complete_due: None,
            shell_complete_errors: HashSet::new(),
            history_loaded: false,
            history_inflight: false,
            history_page_inflight: false,
            resolved_sessions: HashMap::new(),
            resolving_sessions: HashSet::new(),
            resolve_sessions_gen: 0,
            resolve_sessions_unsupported: false,
            history_dialog_gen: 0,
            history_filtered: None,
            sessions_due: None,
            attaching: HashSet::new(),
            screen: Rect::default(),
            sidebar_rows: Vec::new(),
            sidebar_rect: Rect::default(),
            sidebar_scroll: 0,
            sidebar_max_scroll: 0,
            force_clear: false,
            suppress_ac: false,
            shell_tab_requested: false,
            deferred: None,
            expand_batches: HashMap::new(),
            mcp: Vec::new(),
            mcp_loaded: false,
            mcp_fallback: false,
            mcp_inflight: false,
            mcp_poll_at: None,
            sidebar_mcp_rows: Vec::new(),
            sidebar_was_shown: false,
            groups: Vec::new(),
            groups_loaded: false,
            backend_target: BackendTarget::Auto,
            backend_source: BackendSource::Auto,
            switch_backend_rects: Vec::new(),
            status_jump_rect: None,
            status_update_rect: None,
            message_window_size: DEFAULT_MESSAGE_WINDOW_SIZE,
            prefs_path: None,
            update_status: None,
            pending_update_relaunch: None,
            releases_cache: Vec::new(),
            releases_cache_loaded: false,
            releases_cache_inflight: false,
            releases_cache_failed: false,
            releases_cache_include_prerelease: None,
            releases_cache_gen: 0,
            releases_browser: None,
            releases_browser_gen: 0,
            release_notes_gen: 0,
            readonly: false,
            restore_offer: None,
            restore_deferred: Vec::new(),
            restore_rects: None,
        }
    }

    pub fn with_backend(mut self, target: BackendTarget, source: BackendSource) -> Self {
        self.backend_target = target;
        self.backend_source = source;
        self
    }
    pub fn with_message_window_size(mut self, size: usize) -> Self {
        self.message_window_size = size;
        for v in self.views.values_mut() {
            v.set_message_window_size(size);
        }
        self
    }

    pub fn tick(&self) -> u64 {
        (self.start.elapsed().as_millis() / 80) as u64
    }

    pub fn req(&mut self, req: Request, p: Pending) -> bool {
        if !self.connected {
            // Requests can't be answered while disconnected; user actions get feedback.
            match p {
                Pending::Files { .. } => self.files_inflight = false,
                Pending::Dirs { key } => {
                    self.dirs_inflight
                        .remove(&(key.cwd, key.path, key.include_files));
                }
                Pending::Binaries { query } => {
                    self.bins_inflight.remove(&query);
                }
                Pending::ShellComplete { cwd, line } => {
                    self.shell_complete_inflight.remove(&(cwd, line));
                }
                Pending::HistoryBg => self.history_inflight = self.has_history_inflight(),
                Pending::ResolveSessions { queries, .. } => {
                    for q in queries {
                        self.resolving_sessions.remove(&q);
                    }
                }
                Pending::HistoryDialog { .. } => {
                    self.history_inflight = self.has_history_inflight();
                    self.history_page_inflight = self.has_history_dialog_inflight();
                    self.toasts.warn(NOT_CONNECTED);
                }
                Pending::ExpandBatch { batch_id, .. } => {
                    if self.expand_batches.remove(&batch_id).is_some() {
                        self.toasts.warn(NOT_CONNECTED);
                    }
                }
                Pending::ReleasesCache { generation, .. } => {
                    if generation == self.releases_cache_gen {
                        self.releases_cache_inflight = false;
                    }
                }
                Pending::ReleasesCatalog { generation } => {
                    self.on_releases_catalog_error(generation, None);
                    self.toasts.warn(NOT_CONNECTED);
                }
                _ => self.toasts.warn(NOT_CONNECTED),
            }
            return false;
        }
        let id = self.next_id;
        self.next_id += 1;
        if self.client.send(Some(id), req) {
            self.pending.insert(id, p);
            true
        } else {
            false
        }
    }

    /// Asks the backend to attach `sid` and marks it as attaching until the answer arrives.
    fn send_attach(&mut self, sid: String, fg: bool) {
        self.send_attach_with_goal(sid, fg, None);
    }

    fn send_attach_with_goal(&mut self, sid: String, fg: bool, goal: Option<GoalUpdate>) {
        let fg = fg && !self.readonly;
        // Attaching loads the session live, which ends its restore deferral.
        self.restore_deferred
            .retain(|(deferred, _)| *deferred != sid);
        self.attaching.insert(sid.clone());
        let limit = self.views.get(&sid).map_or_else(
            || SessionView::page_size_for(self.message_window_size),
            SessionView::page_size,
        );
        self.req(
            Request::Attach {
                session_id: sid.clone(),
                foreground: fg,
                limit: Some(limit as u32),
                goal,
            },
            Pending::Attach { sid, fg },
        );
    }
    /// Fire-and-forget request; errors are toasted.
    pub fn send(&mut self, req: Request) {
        self.req(req, Pending::Simple { ok: String::new() });
    }

    pub fn set_hint(&mut self, s: impl Into<String>, c: Color) {
        self.set_hint_for(s, c, HINT_DURATION);
    }

    /// Hint shown in the status line until `dur` has passed.
    fn set_hint_for(&mut self, s: impl Into<String>, c: Color, dur: Duration) {
        self.hint = Some((s.into(), c, Instant::now() + dur));
    }

    pub fn cur(&self) -> Option<&SessionView> {
        self.current.as_ref().and_then(|id| self.views.get(id))
    }

    pub fn cur_mut(&mut self) -> Option<&mut SessionView> {
        let id = self.current.clone()?;
        self.views.get_mut(&id)
    }

    /// Active target session: the focused split-view tile in Watch mode, else `current`.
    pub fn active_target_session(&self) -> Option<String> {
        match self.mode {
            Mode::Watch => self
                .watch
                .zoom
                .clone()
                .or_else(|| self.watch.focus.clone())
                .or_else(|| self.current.clone()),
            Mode::Chat => self.current.clone(),
        }
    }

    pub fn clear_autocomplete(&mut self) {
        self.ac = None;
        self.suppress_ac = false;
        self.shell_tab_requested = false;
        self.files_due = None;
        self.shell_complete_due = None;
    }

    pub fn dismiss_autocomplete(&mut self) {
        self.ac = None;
        self.suppress_ac = true;
        self.shell_tab_requested = false;
        self.shell_complete_due = None;
    }

    pub fn clear_shell_complete_cache(&mut self) {
        self.shell_complete_cache.clear();
        self.shell_complete_errors.clear();
    }

    pub fn exit_shell_mode(&mut self) {
        self.shell_mode = false;
        self.clear_autocomplete();
        self.clear_shell_complete_cache();
    }

    pub fn exit_watch_shell_mode(&mut self, tile: &str) -> bool {
        let removed = self.watch.shell_modes.remove(tile);
        if removed {
            self.clear_autocomplete();
            self.clear_shell_complete_cache();
        }
        removed
    }

    pub fn set_watch_focus(&mut self, focus: Option<String>) {
        if self.watch.focus != focus {
            self.watch.focus = focus;
            self.clear_autocomplete();
        }
    }
    pub fn active_shell_mode(&self) -> bool {
        match self.mode {
            Mode::Chat => self.shell_mode,
            Mode::Watch => self
                .watch
                .focus
                .as_ref()
                .is_some_and(|f| self.watch.shell_modes.contains(f)),
        }
    }

    pub fn active_editor(&self) -> Option<&Editor> {
        match self.mode {
            Mode::Chat => Some(&self.editor),
            Mode::Watch => self
                .watch
                .focus
                .as_ref()
                .and_then(|f| self.watch.inputs.get(f)),
        }
    }

    fn active_editor_mut(&mut self) -> Option<&mut Editor> {
        match self.mode {
            Mode::Chat => Some(&mut self.editor),
            Mode::Watch => self
                .watch
                .focus
                .clone()
                .map(|f| self.watch.inputs.entry(f).or_default()),
        }
    }

    /// Working directory of the active session/tile (wrapped in `Some` when non-empty).
    pub fn current_cwd(&self) -> Option<String> {
        let s = if self.mode == Mode::Watch
            && let Some(f) = &self.watch.focus
            && let Some(v) = self.views.get(f)
            && !v.info.cwd.is_empty()
        {
            v.info.cwd.clone()
        } else if let Some(v) = self.cur()
            && !v.info.cwd.is_empty()
        {
            v.info.cwd.clone()
        } else {
            self.cwd.clone()
        };
        (!s.is_empty()).then_some(s)
    }

    fn cwd_of(&self, sid: Option<&str>) -> String {
        sid.and_then(|id| self.views.get(id))
            .map(|v| v.info.cwd.as_str())
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .or_else(|| self.current_cwd())
            .unwrap_or_else(|| self.cwd.clone())
    }
    pub fn agents(&self) -> &[ref_proto::AgentInfo] {
        config_agents(&self.config)
    }

    pub fn models(&self) -> &[ref_proto::ModelInfo] {
        config_models(&self.config)
    }

    /// Whether `sid` is not the session in the foreground chat view.
    pub fn is_background_view(&self, sid: &str) -> bool {
        self.mode == Mode::Watch || self.current.as_deref() != Some(sid)
    }

    /// Name of the session a modal belongs to, shown only when it is not the one in front.
    pub fn modal_origin_name(&self, sid: &str) -> Option<String> {
        self.is_background_view(sid).then(|| {
            self.views
                .get(sid)
                .map(|v| crate::util::session_label(&v.info))
                .unwrap_or_default()
        })
    }

    pub fn agent_color(&self, name: &str) -> Color {
        theme::agent_color(self.agents(), name)
    }

    // -----------------------------------------------------------------------
    // Network events
    // -----------------------------------------------------------------------

    pub fn on_net(&mut self, ev: NetEvent) {
        self.dirty = true;
        match ev {
            NetEvent::Status(s) => self.net_status = Some(s),
            NetEvent::Warn(msg) => self.toasts.warn(msg),
            NetEvent::Connected {
                readonly,
                restore_offer,
            } => {
                let reconnect = self.ever_connected;
                self.connected = true;
                self.ever_connected = true;
                self.readonly = readonly;
                self.restore_offer = restore_offer;
                self.net_status = None;
                self.refused = None;
                self.backend_too_old = None;
                self.watch.subscribed = false;
                // A restarted backend may support McpStatus now.
                self.mcp_fallback = false;
                self.resolve_sessions_unsupported = false;
                self.invalidate_resolved_sessions();
                self.mcp_inflight = false;
                self.mcp_poll_at = None;
                self.dir_cache.clear();
                self.dirs_inflight.clear();
                self.bin_cache.clear();
                self.bins_inflight.clear();
                self.history_inflight = false;
                self.history_page_inflight = false;
                self.sessions_due = None;
                self.invalidate_releases_cache();
                self.releases_browser_gen = self.releases_browser_gen.wrapping_add(1);
                self.release_notes_gen = self.release_notes_gen.wrapping_add(1);
                if readonly {
                    self.init = None;
                    self.mode = Mode::Watch;
                    self.current = None;
                    self.editor.clear();
                    self.shell_mode = false;
                    self.clear_autocomplete();
                    self.draft = DraftConfig::default();
                    self.dialog = None;
                    self.perm = None;
                    self.question = None;
                    self.config = None;
                    self.history_list.clear();
                    self.history_loaded = false;
                    self.mcp.clear();
                    self.mcp_loaded = false;
                    self.groups.clear();
                    self.groups_loaded = false;
                    self.update_status = None;
                    self.req(Request::ListSessions, Pending::LiveList);
                    if reconnect {
                        self.toasts.info("Reconnected");
                        let ids: Vec<String> = self.views.keys().cloned().collect();
                        for sid in ids {
                            self.send_attach(sid, false);
                        }
                    }
                    self.sync_watch();
                    return;
                }
                self.watch.zoom = None;
                let cwd = self.current_cwd();
                self.req(
                    Request::GetConfig { cwd },
                    Pending::Config {
                        toast_warnings: true,
                    },
                );
                self.req(Request::ListSessions, Pending::LiveList);
                self.req(Request::ListGroups, Pending::Groups { ok: None });
                self.refresh_mcp();
                self.req(
                    Request::GetUpdateStatus,
                    Pending::UpdateStatus { verbose: false },
                );
                self.update_autocomplete();
                if reconnect {
                    self.toasts.info("Reconnected");
                    self.defer_views_for_reconnect();
                } else if let Some(plan) = self.init.take() {
                    self.run_init(plan);
                }
            }
            NetEvent::BackendTooOld { protocol } => {
                self.backend_too_old = Some(protocol);
            }
            NetEvent::Disconnected(reason) => {
                if self.connected {
                    self.toasts.warn(format!("Disconnected: {reason}"));
                }
                self.connected = false;
                if !self.ever_connected {
                    self.net_status = Some(reason);
                }
                self.pending.clear();
                self.expand_batches.clear();
                // The reply in flight is lost; the snapshot after reconnecting says if the
                // question is still open.
                if let Some(q) = self.question.as_mut() {
                    q.submitting = false;
                }
                self.attaching.clear();
                self.files_inflight = false;
                self.dirs_inflight.clear();
                self.bins_inflight.clear();
                self.history_inflight = false;
                self.history_page_inflight = false;
                self.sessions_due = None;
                self.mcp_inflight = false;
                self.mcp_poll_at = None;
                self.invalidate_resolved_sessions();
                self.invalidate_releases_cache();
                self.releases_browser_gen = self.releases_browser_gen.wrapping_add(1);
                self.release_notes_gen = self.release_notes_gen.wrapping_add(1);
                if let Some(b) = self.releases_browser.as_mut() {
                    b.loading = false;
                }
                self.sync_releases_dialog(None);
            }
            NetEvent::Refused(reason) => {
                if self.connected {
                    self.toasts.error(reason.clone());
                }
                self.connected = false;
                self.refused = Some(reason.clone());
                if !self.ever_connected {
                    self.net_status = Some(reason);
                }
                self.pending.clear();
                self.expand_batches.clear();
                if let Some(q) = self.question.as_mut() {
                    q.submitting = false;
                }
                self.attaching.clear();
                self.files_inflight = false;
                self.dirs_inflight.clear();
                self.bins_inflight.clear();
                self.history_inflight = false;
                self.history_page_inflight = false;
                self.sessions_due = None;
                self.mcp_inflight = false;
                self.mcp_poll_at = None;
                self.invalidate_resolved_sessions();
                self.invalidate_releases_cache();
                self.releases_browser_gen = self.releases_browser_gen.wrapping_add(1);
                self.release_notes_gen = self.release_notes_gen.wrapping_add(1);
                if let Some(b) = self.releases_browser.as_mut() {
                    b.loading = false;
                }
                self.sync_releases_dialog(None);
            }
            NetEvent::UpdateStatus(status) => {
                if !self.readonly {
                    self.on_update_status_event(status);
                }
            }
            NetEvent::UpdateApplying {
                from_version,
                to_version,
                relaunch,
            } => {
                if !self.readonly {
                    self.on_update_applying(from_version, to_version, relaunch);
                }
            }
            NetEvent::Frame(f) => self.on_frame(f),
        }
    }

    fn run_init(&mut self, plan: InitPlan) {
        if let Some(sid) = plan.session.clone() {
            self.attach_fg_with_goal(&sid, plan.goal);
            if let Some(p) = plan.prompt {
                self.send_prompt(&sid, p, Vec::new());
            }
        } else if plan.continue_last {
            self.init = Some(InitPlan {
                continue_last: false,
                ..plan
            });
            self.req(
                Request::ListHistory {
                    cwd: Some(self.cwd.clone()),
                    limit: Some(1),
                    offset: None,
                    exclude_live: None,
                    creator: None,
                    query: None,
                },
                Pending::Continue,
            );
        } else if plan.watch {
            self.mode = Mode::Watch;
        } else if let Some(p) = plan.prompt {
            self.create_session(Some(PostCreate::Prompt(p, Vec::new())));
        }
    }
    fn on_frame(&mut self, f: ServerFrame) {
        match f {
            ServerFrame::Response {
                id,
                ok,
                result,
                error,
                code,
            } => {
                let Some(p) = self.pending.remove(&id) else {
                    return;
                };
                if ok {
                    self.on_response(p, result);
                } else {
                    self.on_error(
                        p,
                        ReplyError {
                            message: error.unwrap_or_else(|| "request failed".into()),
                            code,
                        },
                    );
                }
            }
            ServerFrame::Event { session_id, event } => self.on_event(session_id, event),
            ServerFrame::Sessions { sessions } => self.on_sessions(sessions),
            ServerFrame::Toast { level, text } => self.toasts.push(level, text),
            // The TUI does not ask for notifications (Hello.notify is empty).
            ServerFrame::Notify { .. } => {}
            ServerFrame::ConfigChanged { warnings } => {
                if self.readonly {
                    return;
                }
                // Skip redundant GetConfig + duplicate warning toast when our own ReloadConfig is in flight.
                let reload_inflight = self
                    .pending
                    .values()
                    .any(|p| matches!(p, Pending::ReloadConfig));
                if !reload_inflight {
                    if !warnings.is_empty() {
                        self.toasts.warn(warnings.join("; "));
                    }
                    let cwd = self.current_cwd();
                    self.req(
                        Request::GetConfig { cwd },
                        Pending::Config {
                            toast_warnings: warnings.is_empty(),
                        },
                    );
                    self.mcp_inflight = false;
                    self.refresh_mcp();
                }
            }
            ServerFrame::GroupsChanged { groups } => {
                if self.readonly {
                    return;
                }
                self.groups = groups;
                self.groups_loaded = true;
                self.sync_stash_dialog();
            }
            ServerFrame::HistoryChanged { .. } => {
                if self.readonly {
                    return;
                }
                self.invalidate_resolved_sessions();
                if matches!(&self.dialog, Some(Dialog::List(d)) if d.kind == Kind::Sessions) {
                    self.history_loaded = false;
                    self.request_sessions_history();
                } else if self.history_loaded || !self.history_list.is_empty() {
                    self.history_inflight = true;
                    self.req(
                        Request::ListHistory {
                            cwd: None,
                            limit: Some(HISTORY_LIST_LIMIT),
                            offset: None,
                            exclude_live: None,
                            creator: None,
                            query: None,
                        },
                        Pending::HistoryBg,
                    );
                }
                if self.history_loaded {
                    self.request_resolve_sessions_for_loaded_views();
                }
            }
            ServerFrame::UpdateStatus { status } => {
                if !self.readonly {
                    self.on_update_status_event(status);
                }
            }
            ServerFrame::UpdateApplying {
                from_version,
                to_version,
                relaunch,
            } => {
                if !self.readonly {
                    self.on_update_applying(from_version, to_version, relaunch);
                }
            }
            ServerFrame::RestoreOffer {
                offer,
                restored_ids,
            } => self.on_restore_offer(offer, restored_ids),
        }
    }

    fn on_error(&mut self, p: Pending, err: ReplyError) {
        match p {
            Pending::Attach { sid, fg } => {
                self.attaching.remove(&sid);
                if fg && self.current.as_deref() == Some(sid.as_str()) {
                    // E.g. an empty session that didn't survive a backend restart.
                    let empty = self.views.get(&sid).is_none_or(|v| v.is_empty());
                    if let Some(v) = self.views.get_mut(&sid) {
                        v.closed = true;
                        v.info.live = false;
                        v.info.status = SessionStatus::Idle;
                        v.pending_jump_target = None;
                        v.jump_probe = None;
                    }
                    if empty {
                        self.views.remove(&sid);
                        self.current = None;
                        self.toasts.warn("Session is gone (backend restarted)");
                    } else {
                        self.toasts.error(format!(
                            "Cannot open session: {err} — your next prompt starts a new session"
                        ));
                    }
                } else if fg {
                    if let Some(v) = self.views.get_mut(&sid) {
                        v.pending_jump_target = None;
                        v.jump_probe = None;
                    }
                    self.toasts.error(format!("Cannot open session: {err}"));
                } else {
                    self.views.remove(&sid);
                }
            }
            Pending::MessagesRange {
                sid, generation, ..
            } => {
                // Stop asking until the next snapshot / reset (no retry loop); keep the rest.
                if let Some(v) = self
                    .views
                    .get_mut(&sid)
                    .filter(|v| v.history_gen == generation)
                {
                    v.range_pending = None;
                    v.range_halted = true;
                    v.jump_probe = None;
                }
            }
            Pending::Prompt { sid, text, key, .. } => {
                if let Some(v) = self.views.get_mut(&sid) {
                    v.queued.retain(|q| Some(q.key) != key);
                }
                if self.editor.is_empty() && !text.is_empty() && self.mode == Mode::Chat {
                    self.editor.set_text(&text);
                }
                self.toasts.error(format!("Prompt not sent: {err}"));
            }
            Pending::Files { .. } => {
                self.files_inflight = false;
            }
            Pending::Dirs { key } => {
                self.dirs_inflight
                    .remove(&(key.cwd.clone(), key.path.clone(), key.include_files));
                if err.code.as_deref() == Some(ref_proto::ERR_DIR_NOT_FOUND) {
                    self.dir_cache.insert(
                        key,
                        DirListing {
                            resolved_path: String::new(),
                            dirs: Vec::new(),
                            files: Vec::new(),
                            not_found: true,
                        },
                    );
                    self.refresh_cd_dialog();
                    self.update_autocomplete();
                }
            }
            Pending::Binaries { query } => {
                self.bins_inflight.remove(&query);
            }
            Pending::ShellComplete { cwd, line } => {
                self.shell_complete_inflight
                    .remove(&(cwd.clone(), line.clone()));
                self.shell_complete_errors.insert((cwd, line));
                self.update_autocomplete();
            }
            Pending::HistoryDialog { .. } => {
                self.history_inflight = self.has_history_inflight();
                self.history_page_inflight = self.has_history_dialog_inflight();
                self.toasts.error(err.message);
            }
            Pending::HistoryBg => {
                self.history_inflight = self.has_history_inflight();
            }
            Pending::ResolveSessions {
                queries,
                generation,
            } => {
                if generation == self.resolve_sessions_gen {
                    for q in &queries {
                        self.resolving_sessions.remove(q);
                    }
                }
                let lower = err.message.to_ascii_lowercase();
                if err.code.as_deref() == Some("unknown_op")
                    || (lower.contains("unknown variant") && lower.contains("resolve_sessions"))
                {
                    self.resolve_sessions_unsupported = true;
                }
            }
            Pending::SwitchSession { query } => {
                self.history_inflight = self.has_history_inflight();
                self.switch_session_by_query(&query, true);
            }
            Pending::PinSession { query } => {
                self.history_inflight = self.has_history_inflight();
                self.pin_session_by_query(&query, true);
            }
            Pending::Continue => {
                self.init = None;
                self.toasts.warn(format!("No session to continue: {err}"));
            }
            Pending::Mcp => {
                // Older backend ("unknown op" / deserialize error): use the GetConfig lines.
                self.mcp_inflight = false;
                self.mcp_fallback = true;
                if let Some(c) = &self.config {
                    let lines = c.mcp.clone();
                    self.set_mcp_lines(&lines);
                } else {
                    self.mcp_poll_at = Some(Instant::now());
                }
            }
            Pending::ConfigMcp => self.mcp_inflight = false,
            Pending::Permission => {
                let gone = err.code.as_deref() == Some(ref_proto::ERR_NO_PENDING_PERMISSION)
                    || err.message == ref_proto::NO_PENDING_PERMISSION; // remove fallback with protocol 5
                if !gone {
                    self.toasts.error(err.message);
                }
            }
            Pending::Question { sid, call_id } => {
                let answered_elsewhere = err.code.as_deref()
                    == Some(ref_proto::ERR_NO_PENDING_QUESTION)
                    || err.message == NO_PENDING_QUESTION; // remove fallback with protocol 5
                if answered_elsewhere {
                    // Answered somewhere else: nothing to say.
                    self.close_question(&sid, &call_id);
                } else if let Some(q) = self.question.as_mut().filter(|q| q.call_id == call_id) {
                    q.submitting = false;
                    q.error = Some(err.message);
                }
            }
            Pending::Unqueue { sid, key } => {
                if let Some(q) = self.views.get_mut(&sid).and_then(|v| v.queued_mut(key)) {
                    q.removing = false;
                }
                self.toasts
                    .error(format!("Cannot remove queued prompt: {err}"));
            }
            Pending::ExpandBatch { batch_id, index } => {
                let cmd_name = self
                    .expand_batches
                    .get(&batch_id)
                    .and_then(|b| b.spans.get(index))
                    .map(|s| format!("/{}", s.name))
                    .unwrap_or_else(|| "command".into());
                self.fail_expand_batch(batch_id, format!("Failed to expand {cmd_name}: {err}"));
            }
            Pending::UpdateStatus { verbose: false } | Pending::AckUpdated => {}
            Pending::ReleasesCache { generation, .. } => {
                if generation == self.releases_cache_gen {
                    self.releases_cache_inflight = false;
                    self.releases_cache_failed = true;
                }
            }
            Pending::ReleasesCatalog { generation } => {
                self.on_releases_catalog_error(generation, Some(err.message));
            }
            Pending::ReleaseNotes { generation, .. } => {
                if generation == self.release_notes_gen {
                    self.toasts.error(err.message);
                }
            }
            Pending::AnswerRestore => {
                // Answered by another client, or a new session dropped the offer meanwhile.
                if err.code.as_deref() != Some(ref_proto::ERR_NO_RESTORE_OFFER) {
                    self.toasts.error(err.message);
                }
            }
            _ => self.toasts.error(err.message),
        }
    }

    fn on_response(&mut self, p: Pending, result: Value) {
        match p {
            Pending::Permission => {}
            Pending::Question { sid, call_id } => self.close_question(&sid, &call_id),
            Pending::Config { toast_warnings } => self.on_config_response(&result, toast_warnings),
            Pending::ReloadConfig => self.on_reload_config_response(&result),
            Pending::LiveList => match sessions_of(&result) {
                Ok(s) => self.on_sessions(s),
                Err(e) => self
                    .toasts
                    .error(format!("Malformed sessions response: {e}")),
            },
            Pending::Created { post } => {
                let info = match session_info_of(&result) {
                    Ok(i) => i,
                    Err(e) => {
                        self.toasts
                            .error(format!("Malformed create_session response: {e}"));
                        return;
                    }
                };
                let sid = info.id.clone();
                let window_size = self.message_window_size;
                self.views.entry(sid.clone()).or_insert_with(|| {
                    SessionView::new(info, true).with_message_window_size(window_size)
                });
                self.attach_fg(&sid);
                match post {
                    Some(PostCreate::Prompt(t, imgs)) => self.send_prompt(&sid, t, imgs),
                    Some(PostCreate::Shell(cmd_str)) => {
                        self.req(
                            Request::Shell {
                                session_id: sid,
                                command: cmd_str,
                            },
                            Pending::Simple { ok: String::new() },
                        );
                    }
                    None => {}
                }
            }
            Pending::Attach { sid, fg } => {
                self.attaching.remove(&sid);
                let snap = result
                    .get("snapshot")
                    .and_then(|s| serde_json::from_value::<SessionSnapshot>(s.clone()).ok());
                let Some(snap) = snap else {
                    self.toasts.error("Malformed attach response");
                    return;
                };
                // Keep an existing view's flag: it may have changed while the request was in flight
                // (e.g. a background tile was zoomed while its attach was in flight).
                let window_size = self.message_window_size;
                let needs_history = snapshot_has_cross_session_links(&snap);
                let v = self.views.entry(sid.clone()).or_insert_with(|| {
                    SessionView::new(snap.info.clone(), fg).with_message_window_size(window_size)
                });
                v.set_message_window_size(window_size);
                v.load_snapshot(snap);
                if !self.readonly {
                    if self.history_loaded {
                        if let Some(v) = self.views.get(&sid) {
                            let queries =
                                self.collect_unresolved_session_queries(v.messages.iter());
                            self.send_resolve_sessions(queries);
                        }
                    } else if needs_history {
                        self.ensure_history_loaded();
                    }
                }
                if fg
                    || self.current.as_deref() == Some(sid.as_str())
                    || self.watch.zoom.as_deref() == Some(sid.as_str())
                {
                    self.resolve_pending_jump_target(&sid);
                }
            }
            Pending::HistoryDialog {
                creator,
                query,
                offset,
                append,
                generation,
            } => {
                self.history_inflight = self.has_history_inflight();
                self.history_page_inflight = self.has_history_dialog_inflight();
                self.on_history_dialog_response(
                    &result, creator, query, offset, append, generation,
                );
            }
            Pending::HistoryBg => {
                self.history_inflight = self.has_history_inflight();
                if let Ok(s) = sessions_of(&result) {
                    self.history_loaded = true;
                    self.history_list = s;
                    self.update_autocomplete();
                    self.refresh_session_dialog();
                    self.request_resolve_sessions_for_loaded_views();
                }
            }
            Pending::SwitchSession { query } => {
                self.history_inflight = self.has_history_inflight();
                if let Ok(s) = sessions_of(&result) {
                    self.history_loaded = true;
                    self.history_list = s;
                    self.request_resolve_sessions_for_loaded_views();
                }
                self.switch_session_by_query(&query, true);
            }
            Pending::PinSession { query } => {
                self.history_inflight = self.has_history_inflight();
                if let Ok(s) = sessions_of(&result) {
                    self.history_loaded = true;
                    self.history_list = s;
                    self.request_resolve_sessions_for_loaded_views();
                }
                self.pin_session_by_query(&query, true);
            }
            Pending::Continue => self.on_continue_response(&result),
            Pending::Undo { sid, count } => {
                let t = match text_of(&result) {
                    Ok(t) => t,
                    Err(e) => {
                        self.toasts.error(format!("Malformed undo response: {e}"));
                        return;
                    }
                };
                let images = response_images(&result);
                let what = match count {
                    Some(1) => "Undid 1 message".to_string(),
                    Some(n) => format!("Undid {n} messages"),
                    None => "Undid last prompt".to_string(),
                };
                // Undo also clears the server queue.
                if let Some(v) = self.views.get_mut(&sid) {
                    v.queued.clear();
                }
                // Only human prompts come back (text and images are empty otherwise).
                if !t.trim().is_empty() || !images.is_empty() {
                    self.restore_prompt(&sid, t, images);
                }
                self.toasts.info(what);
            }
            Pending::Closed { name } => {
                if !name.is_empty() {
                    self.toasts.info(format!("Closed \"{name}\""));
                }
                if matches!(&self.dialog, Some(Dialog::List(d)) if d.kind == Kind::Sessions) {
                    // The closed session moves to History.
                    self.request_sessions_history();
                }
            }
            Pending::DraftCd => {
                let path = parse_field::<String>(&result, "path").unwrap_or_default();
                if !path.is_empty() {
                    self.apply_draft_cwd(path);
                }
            }
            Pending::Expand { sid, images } => {
                let t = match text_of(&result) {
                    Ok(t) => t.to_string(),
                    Err(e) => {
                        self.toasts.error(format!("Malformed expand response: {e}"));
                        return;
                    }
                };
                if t.trim().is_empty() && images.is_empty() {
                    self.toasts.warn("Command expanded to nothing");
                    return;
                }
                self.send_expanded_prompt(sid, t, images);
            }
            Pending::ExpandBatch { batch_id, index } => {
                let t = match text_of(&result) {
                    Ok(t) => t.to_string(),
                    Err(e) => {
                        self.fail_expand_batch(batch_id, format!("Malformed expand response: {e}"));
                        return;
                    }
                };
                self.finish_expand_batch_item(batch_id, index, t);
            }
            Pending::Files { query } => self.on_files_response(&query, &result),
            Pending::Dirs { key } => self.on_dirs_response(key, &result),
            Pending::Binaries { query } => self.on_binaries_response(query, &result),
            Pending::ShellComplete { cwd, line } => {
                self.on_complete_shell_response(cwd, line, &result)
            }
            Pending::Cwd { sid } => match session_info_of(&result) {
                Ok(info) => {
                    if self.current.as_deref() == Some(sid.as_str()) {
                        // New sessions, `@` mentions and exports follow the directory.
                        self.cwd = info.cwd.clone();
                    }
                    self.toasts
                        .info(format!("Working directory: {}", text::tilde(&info.cwd)));
                    if let Some(v) = self.views.get_mut(&sid) {
                        v.set_info(info);
                    }
                    self.dir_cache.clear();
                    let cwd = self.current_cwd();
                    self.req(
                        Request::GetConfig { cwd },
                        Pending::Config {
                            toast_warnings: true,
                        },
                    );
                    self.mcp_inflight = false;
                    self.refresh_mcp();
                    self.update_autocomplete();
                }
                Err(e) => self
                    .toasts
                    .error(format!("Malformed set_cwd response: {e}")),
            },
            Pending::Simple { ok } => {
                if result.get("session").is_some() {
                    match session_info_of(&result) {
                        Ok(info) => {
                            if let Some(s) = self.live.iter_mut().find(|s| s.id == info.id) {
                                *s = info.clone();
                            }
                            if let Some(v) = self.views.get_mut(&info.id) {
                                v.set_info(info);
                            }
                            self.refresh_session_dialog();
                        }
                        Err(e) => {
                            self.toasts
                                .error(format!("Malformed session response: {e}"));
                            return;
                        }
                    }
                }
                if !ok.is_empty() {
                    self.toasts.info(ok);
                }
            }
            Pending::Variant => match session_info_of(&result) {
                Ok(info) => {
                    let v = info
                        .model
                        .variant
                        .clone()
                        .unwrap_or_else(|| "default".into());
                    if let Some(view) = self.views.get_mut(&info.id) {
                        view.set_info(info);
                    }
                    self.toasts.info(format!("Variant: {v}"));
                }
                Err(e) => self
                    .toasts
                    .error(format!("Malformed set_variant response: {e}")),
            },
            Pending::SetPinned => match session_info_of(&result) {
                Ok(info) => {
                    let pinned = info.pinned_at.is_some();
                    let label = crate::util::session_label(&info);
                    if let Some(v) = self.views.get_mut(&info.id) {
                        v.set_info(info.clone());
                    }
                    if let Some(s) = self.live.iter_mut().find(|s| s.id == info.id) {
                        *s = info.clone();
                    }
                    if let Some(s) = self.history_list.iter_mut().find(|s| s.id == info.id) {
                        *s = info.clone();
                    }
                    if let Some(cache) = &mut self.history_filtered
                        && let Some(s) = cache.sessions.iter_mut().find(|s| s.id == info.id)
                    {
                        *s = info;
                    }
                    self.refresh_session_dialog();
                    self.toasts.info(if pinned {
                        format!("Pinned \"{label}\"")
                    } else {
                        format!("Unpinned \"{label}\"")
                    });
                }
                Err(e) => self
                    .toasts
                    .error(format!("Malformed set_pinned response: {e}")),
            },
            Pending::SetGoal => match session_info_of(&result) {
                Ok(info) => {
                    let summary = format_goal_summary(info.goal.as_ref());
                    self.sync_live_and_history_info(&info);
                    if let Some(v) = self.views.get_mut(&info.id) {
                        v.set_info(info);
                    }
                    self.refresh_session_dialog();
                    self.toasts.info(summary);
                }
                Err(e) => self
                    .toasts
                    .error(format!("Malformed set_goal response: {e}")),
            },
            Pending::Export => match parse_field::<String>(&result, "path") {
                Ok(p) => self.toasts.info(format!("Exported to {p}")),
                Err(e) => self.toasts.error(format!("Malformed export response: {e}")),
            },
            Pending::Text { title } => match text_of(&result) {
                Ok(text) => self.dialog = Some(Dialog::Help(HelpDialog::text(&title, text))),
                Err(e) => self.toasts.error(format!("Malformed response: {e}")),
            },
            Pending::Prompt {
                sid,
                text,
                images,
                key,
            } => self.on_prompt_sent(&sid, text, images, key, &result),
            Pending::MessagesRange {
                sid,
                generation,
                start_seq,
                end_seq,
                kind,
            } => {
                self.on_messages_range_response(&sid, generation, start_seq, end_seq, kind, &result)
            }
            Pending::Unqueue { sid, key } => self.on_unqueue_response(&sid, key, &result),
            Pending::Mcp => {
                self.mcp_inflight = false;
                let servers = result
                    .get("servers")
                    .map(|s| serde_json::from_value::<Vec<ref_proto::McpServerStatus>>(s.clone()));
                match servers {
                    Some(Ok(list)) => {
                        let entries = list
                            .iter()
                            .map(crate::ui::mcp::McpEntry::from_status)
                            .collect();
                        self.set_mcp(entries);
                    }
                    _ => self.on_error(Pending::Mcp, "malformed mcp_status response".into()),
                }
            }
            Pending::ConfigMcp => {
                self.mcp_inflight = false;
                match parse_field::<ServerConfigInfo>(&result, "config") {
                    Ok(c) => self.set_mcp_lines(&c.mcp),
                    Err(e) => self
                        .toasts
                        .error(format!("Malformed config from backend: {e}")),
                }
            }
            Pending::RetryNow => {
                if flag_of(&result, "retried") {
                    self.toasts.info("Retrying now…");
                } else {
                    self.toasts.warn("Session is not waiting to retry");
                }
            }
            Pending::RunToolNow => {
                if flag_of(&result, "ran") {
                    self.toasts.info("Running tool now…");
                } else {
                    self.toasts.warn("Tool is not delayed");
                }
            }
            Pending::Groups { ok } => self.on_groups_response(&result, ok),
            Pending::StashAll => {
                let count = result
                    .get("group")
                    .and_then(|g| g.get("members"))
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                let msg = if count == 0 {
                    Some("No live sessions to stash".to_string())
                } else {
                    Some(format!(
                        "Stashed {count} session{}",
                        if count == 1 { "" } else { "s" }
                    ))
                };
                self.on_groups_response(&result, msg);
            }
            Pending::CreateGroup => {
                self.on_groups_response(&result, Some("Created stash group".into()));
            }
            Pending::RestoreGroup => {
                let n = parse_field::<Vec<String>>(&result, "restored_ids")
                    .map(|v| v.len())
                    .unwrap_or(0);
                let msg = if n == 0 {
                    Some("No restorable sessions in group".into())
                } else {
                    Some(format!(
                        "Restored {n} session{}",
                        if n == 1 { "" } else { "s" }
                    ))
                };
                self.on_groups_response(&result, msg);
                self.req(Request::ListSessions, Pending::LiveList);
            }
            Pending::RestoreGroupMember => {
                let restored = flag_of(&result, "restored");
                let msg = if restored {
                    "Restored session".into()
                } else {
                    "Session is already live".into()
                };
                self.on_groups_response(&result, Some(msg));
                self.req(Request::ListSessions, Pending::LiveList);
            }
            Pending::ResolveSessions {
                queries,
                generation,
            } => self.on_resolve_sessions_response(queries, generation, &result),
            Pending::UpdateStatus { verbose } => self.on_update_status_response(&result, verbose),
            Pending::ReleaseNotes {
                tag,
                return_to_releases,
                generation,
            } => self.on_release_notes_response(tag, return_to_releases, generation, result),
            Pending::ReleasesCatalog { generation } => {
                self.on_releases_catalog_response(generation, result)
            }
            Pending::ReleasesCache {
                include_prerelease,
                generation,
            } => self.on_releases_cache_response(include_prerelease, generation, result),
            Pending::ApplyUpdate => self.on_apply_update_response(&result),
            Pending::AckUpdated => {
                if let Ok(status) = parse_field::<UpdateStatusInfo>(&result, "status") {
                    self.update_status = Some(status);
                }
            }
            Pending::AnswerRestore => self.on_answer_restore_response(&result),
        }
    }
    fn on_config_response(&mut self, result: &Value, toast_warnings: bool) {
        let Some(c) = self.parse_and_apply_config(result) else {
            return;
        };
        if toast_warnings && !c.warnings.is_empty() {
            self.toasts.warn(c.warnings.join("; "));
        }
        if !self.mcp_fallback {
            self.refresh_mcp();
        }
    }

    fn on_reload_config_response(&mut self, result: &Value) {
        let Some(c) = self.parse_and_apply_config(result) else {
            return;
        };
        let warnings = parse_field::<Vec<String>>(result, "warnings")
            .ok()
            .unwrap_or(c.warnings);
        self.mcp_inflight = false;
        self.refresh_mcp();
        self.toasts.info("Configuration reloaded");
        if !warnings.is_empty() {
            self.toasts.warn(warnings.join("; "));
        }
    }

    fn parse_and_apply_config(&mut self, result: &Value) -> Option<ServerConfigInfo> {
        let parsed = result
            .get("config")
            .map(|c| serde_json::from_value::<ServerConfigInfo>(c.clone()));
        if let Some(Err(e)) = &parsed {
            self.toasts
                .error(format!("Malformed config from backend: {e}"));
        }
        let Some(Ok(c)) = parsed else {
            return None;
        };
        if let Some(t) = c.tui.get("thinking").and_then(Value::as_bool) {
            self.thinking = t;
        }
        if let Some(t) = c.tui.get("details").and_then(Value::as_bool) {
            self.details = t;
        }
        if let Some(t) = c.tui.get("sidebar").and_then(Value::as_bool) {
            self.sidebar = t;
        }
        if self.mcp_fallback || !self.mcp_loaded {
            let lines = c.mcp.clone();
            self.set_mcp_lines(&lines);
        }
        self.config = Some(c.clone());
        for v in self.views.values_mut() {
            v.chat.invalidate();
        }
        self.update_autocomplete();
        Some(c)
    }
    /// Answer to `--continue`: attach the newest session here, or stay on empty startup.
    fn on_continue_response(&mut self, result: &Value) {
        let s = match sessions_of(result) {
            Ok(s) => s,
            Err(e) => {
                self.toasts
                    .error(format!("Malformed continue response: {e}"));
                return;
            }
        };
        let Some(info) = s.first() else {
            self.init = None;
            self.toasts.warn("No previous session in this directory");
            return;
        };
        let sid = info.id.clone();
        let window_size = self.message_window_size;
        self.views.entry(sid.clone()).or_insert_with(|| {
            SessionView::new(info.clone(), true).with_message_window_size(window_size)
        });
        let init = self.init.take();
        let goal = init.as_ref().and_then(|i| i.goal.clone());
        self.attach_fg_with_goal(&sid, goal);
        if let Some(p) = init.and_then(|i| i.prompt) {
            self.send_prompt(&sid, p, Vec::new());
        }
    }

    fn on_files_response(&mut self, query: &str, result: &Value) {
        self.files_inflight = false;
        let files: Vec<String> = match parse_field(result, "files") {
            Ok(f) => f,
            Err(e) => {
                self.toasts.error(format!("Malformed file list: {e}"));
                return;
            }
        };
        if let Some((start, q)) = self.active_editor().and_then(Editor::mention)
            && q == query
        {
            let items: Vec<(String, String, String)> = files
                .into_iter()
                .map(|f| (format!("@{f} "), f, String::new()))
                .collect();
            let prev = self.ac.take();
            self.ac =
                Autocomplete::new(AcKind::File, " files ", items, start, false, prev.as_ref());
        }
        if let Some(w) = self.files_want.take()
            && w != query
        {
            self.request_files(w);
        }
    }

    fn on_dirs_response(&mut self, key: DirKey, result: &Value) {
        self.dirs_inflight
            .remove(&(key.cwd.clone(), key.path.clone(), key.include_files));
        let path = parse_field::<String>(result, "path").unwrap_or_default();
        let dirs = parse_field::<Vec<String>>(result, "dirs").unwrap_or_default();
        let files = parse_field::<Vec<String>>(result, "files").unwrap_or_default();
        self.dir_cache.insert(
            key,
            DirListing {
                resolved_path: path,
                dirs,
                files,
                not_found: false,
            },
        );
        self.refresh_cd_dialog();
        self.update_autocomplete();
    }

    fn on_binaries_response(&mut self, query: String, result: &Value) {
        self.bins_inflight.remove(&query);
        if let Ok(list) = parse_field::<Vec<String>>(result, "binaries") {
            self.bin_cache.insert(query, list);
            self.update_autocomplete();
        }
    }

    fn on_complete_shell_response(&mut self, cwd: String, line: String, result: &Value) {
        self.shell_complete_inflight
            .remove(&(cwd.clone(), line.clone()));
        let items = match parse_field::<Vec<ref_proto::ShellCompletionItem>>(result, "items") {
            Ok(items) => items,
            Err(e) => {
                self.toasts
                    .warn(format!("Malformed shell completions: {e}"));
                self.shell_complete_errors.insert((cwd, line));
                self.update_autocomplete();
                return;
            }
        };
        self.shell_complete_errors
            .remove(&(cwd.clone(), line.clone()));
        self.shell_complete_cache
            .insert(ShellCompleteKey { cwd, line }, items);
        self.update_autocomplete();
    }

    fn on_messages_range_response(
        &mut self,
        sid: &str,
        generation: u64,
        requested_start: usize,
        requested_end: usize,
        kind: RangeKind,
        result: &Value,
    ) {
        let parsed = (|| -> Result<(Vec<Message>, usize), String> {
            let msgs: Vec<Message> = parse_field(result, "messages")?;
            let _more: bool = parse_field(result, "more_before")?;
            let actual_start = result
                .get("start_seq")
                .and_then(Value::as_u64)
                .map_or(requested_start, |s| s as usize);
            Ok((msgs, actual_start))
        })();
        let (msgs, actual_start) = match parsed {
            Ok(x) => x,
            Err(e) => {
                if let Some(v) = self
                    .views
                    .get_mut(sid)
                    .filter(|v| v.history_gen == generation)
                {
                    v.range_pending = None;
                    v.jump_probe = None;
                }
                self.toasts.error(format!("Malformed history page: {e}"));
                return;
            }
        };
        let (total, page) = {
            let Some(v) = self.views.get_mut(sid) else {
                return;
            };
            if v.history_gen != generation {
                return;
            }
            v.range_pending = None;
            v.range_halted = false;
            (v.total_messages, v.page_size() as u64)
        };
        if !self.readonly {
            if self.history_loaded {
                self.request_resolve_sessions_for(&msgs);
            } else if msgs.iter().any(message_has_cross_session_links) {
                self.ensure_history_loaded();
            }
        }
        match kind {
            RangeKind::Prepend => {
                if let Some(v) = self.views.get_mut(sid) {
                    v.prepend_page(msgs, actual_start as u64);
                }
            }
            RangeKind::Append => {
                if let Some(v) = self.views.get_mut(sid) {
                    v.append_page(msgs, actual_start as u64);
                }
            }
            RangeKind::Jump {
                target_seq,
                follow,
                retried,
            } => {
                if !retried
                    && let Some(t) = target_seq
                    && (msgs.is_empty() || actual_start + msgs.len() <= t as usize)
                    && actual_start < t as usize
                {
                    let start = t;
                    let end = total.min(t.saturating_add(page));
                    if start < end {
                        if self.req(
                            Request::Messages {
                                session_id: sid.to_string(),
                                before: None,
                                start_seq: Some(start),
                                end_seq: Some(end),
                                limit: Some(page as u32),
                            },
                            Pending::MessagesRange {
                                sid: sid.to_string(),
                                generation,
                                start_seq: start as usize,
                                end_seq: end as usize,
                                kind: RangeKind::Jump {
                                    target_seq: Some(t),
                                    follow,
                                    retried: true,
                                },
                            },
                        ) && let Some(v) = self.views.get_mut(sid)
                            && v.history_gen == generation
                        {
                            v.range_pending = Some((generation, start as usize, end as usize));
                        }
                        return;
                    }
                }
                if let Some(v) = self.views.get_mut(sid) {
                    v.replace_range(msgs, actual_start as u64);
                    if follow {
                        v.pending_jump_seq = None;
                        v.chat.scroll_to_bottom(false);
                    } else if let Some(seq) = target_seq {
                        v.pending_jump_seq = Some(seq);
                        v.chat.follow = false;
                    }
                }
            }
            RangeKind::JumpProbe => {
                let matched_seq = self
                    .views
                    .get(sid)
                    .and_then(|v| v.jump_probe.as_ref())
                    .and_then(|probe| match &probe.target {
                        JumpTarget::MessageId(id) => msgs
                            .iter()
                            .position(|m| m.id == *id)
                            .map(|i| actual_start as u64 + i as u64),
                        JumpTarget::ToolMatch { kind, needle } => {
                            find_matching_tool_seq(actual_start as u64, &msgs, *kind, needle)
                        }
                        JumpTarget::Seq(_) => None,
                    });
                if let Some(seq) = matched_seq {
                    if let Some(v) = self.views.get_mut(sid) {
                        v.jump_probe = None;
                        v.replace_range(msgs, actual_start as u64);
                    }
                    self.jump_to_message(sid, seq + 1);
                    return;
                }
                let has_more = if let Some(v) = self.views.get_mut(sid)
                    && let Some(probe) = v.jump_probe.as_mut()
                {
                    if let Some(cands) = &mut probe.candidates {
                        let got_start = actual_start as u64;
                        let got_end = got_start + msgs.len() as u64;
                        let req_start = requested_start as u64;
                        let req_end = requested_end as u64;
                        if msgs.is_empty() {
                            cands.retain(|&c| c < req_start || c >= req_end);
                        } else {
                            let top = cands.first().copied();
                            cands.retain(|&c| c < got_start || c >= got_end);
                            if let Some(t) = top
                                && cands.first() == Some(&t)
                            {
                                if req_start == t && req_end == t + 1 {
                                    cands.remove(0);
                                } else {
                                    probe.force_single = Some(t);
                                }
                            }
                        }
                        !cands.is_empty() && probe.probes_sent < MAX_JUMP_PROBES
                    } else {
                        probe.next_end > 0 && probe.probes_sent < MAX_JUMP_PROBES
                    }
                } else {
                    false
                };
                if has_more {
                    self.send_next_jump_probe(sid);
                } else if let Some(v) = self.views.get_mut(sid) {
                    v.jump_probe = None;
                }
            }
        }
    }

    fn on_groups_response(&mut self, result: &Value, ok: Option<String>) {
        match parse_field::<Vec<StashGroup>>(result, "groups") {
            Ok(groups) => {
                self.groups = groups;
                self.groups_loaded = true;
                self.sync_stash_dialog();
                if let Some(msg) = ok
                    && !msg.is_empty()
                {
                    self.toasts.info(msg);
                }
            }
            Err(e) => self
                .toasts
                .error(format!("Malformed stash groups response: {e}")),
        }
    }

    fn on_unqueue_response(&mut self, sid: &str, key: u64, result: &Value) {
        let Some(v) = self.views.get_mut(sid) else {
            return;
        };
        if !flag_of(result, "removed") {
            // Delivered first: the row goes away once the message is in the transcript.
            if let Some(q) = v.queued_mut(key) {
                q.removing = false;
            }
            self.toasts
                .info("Already sent; the prompt can no longer be removed");
            return;
        }
        // Back into the input box so it can be edited and sent again. The response has
        // the image bytes (rows built from server messages only hold stubs).
        let Some(i) = v.queued.iter().position(|q| q.key == key) else {
            return;
        };
        let q = v.queued.remove(i);
        let text = text_of(result).map_or(q.text, str::to_string);
        let images = restored_images(result, q.images);
        self.restore_prompt(sid, &text, images);
    }

    // -----------------------------------------------------------------------
    // MCP status
    // -----------------------------------------------------------------------

    /// Requests fresh MCP status (McpStatus, or GetConfig on older backends). No-op while a
    /// request is in flight.
    pub fn refresh_mcp(&mut self) {
        if self.readonly {
            return;
        }
        if !self.connected {
            // Re-requested on reconnect; don't keep a poll deadline that can't be served.
            self.mcp_poll_at = None;
            return;
        }
        if self.mcp_inflight {
            return;
        }
        self.mcp_inflight = true;
        self.mcp_poll_at = None;
        let cwd = self.current_cwd();
        if self.mcp_fallback {
            self.req(Request::GetConfig { cwd }, Pending::ConfigMcp);
        } else {
            self.req(Request::McpStatus { cwd }, Pending::Mcp);
        }
        self.mcp_inflight = self
            .pending
            .values()
            .any(|p| matches!(p, Pending::Mcp | Pending::ConfigMcp));
    }

    fn set_mcp_lines(&mut self, lines: &[(String, String)]) {
        let entries = lines
            .iter()
            .map(|(n, l)| crate::ui::mcp::McpEntry::from_line(n, l))
            .collect();
        self.set_mcp(entries);
    }

    fn set_mcp(&mut self, entries: Vec<crate::ui::mcp::McpEntry>) {
        self.mcp = crate::ui::mcp::sorted(entries);
        self.mcp_loaded = true;
        // Poll only while something is still connecting.
        self.mcp_poll_at = self
            .mcp
            .iter()
            .any(|e| e.connecting())
            .then(|| Instant::now() + MCP_POLL);
    }

    /// `/mcp`: read-only dialog of servers, errors and tools.
    pub fn open_mcp(&mut self, select: Option<&str>) {
        if self.readonly {
            return;
        }
        self.dialog = Some(Dialog::Mcp(crate::ui::mcp::McpDialog::new(select)));
        self.refresh_mcp();
    }

    fn on_event(&mut self, sid: String, ev: SessionEvent) {
        let closed = matches!(ev, SessionEvent::Closed);
        let in_background = self.is_background_view(&sid);
        let Some(v) = self.views.get_mut(&sid) else {
            return;
        };
        if !v.loaded && !closed {
            // Events before the snapshot are already reflected in it.
            return;
        }
        if let SessionEvent::Error { text } = &ev
            && in_background
        {
            let name = crate::util::session_label(&v.info);
            self.toasts.error(text::truncate(
                &format!("{name}: {}", text::one_line(text)),
                TOAST_ERROR_MAX_CHARS,
            ));
        }
        let info_update = match &ev {
            SessionEvent::Info { info } => Some(info.clone()),
            _ => None,
        };
        let needs_history = event_has_cross_session_links(&ev);
        v.apply(ev);
        if let Some(info) = info_update {
            self.sync_live_and_history_info(&info);
            self.refresh_session_dialog();
        }
        if closed {
            if self.watch.zoom.as_deref() == Some(sid.as_str()) {
                self.watch.zoom = None;
                self.clear_selection();
                self.clear_scrub();
                self.toasts.warn("Session closed");
            }
            if self.watch.scrub_tile.as_deref() == Some(sid.as_str()) {
                self.watch.scrub_tile = None;
            }
            if self.current.as_deref() == Some(sid.as_str()) {
                self.views.remove(&sid);
                self.current = None;
                self.perm = None;
                self.question = None;
                self.toasts.warn("Session closed");
            } else if !self.views.get(&sid).is_some_and(|v| v.foreground) {
                self.views.remove(&sid);
            }
        } else if needs_history && !self.readonly {
            if self.history_loaded {
                if let Some(v) = self.views.get(&sid) {
                    let queries = self.collect_unresolved_session_queries(v.messages.iter());
                    self.send_resolve_sessions(queries);
                }
            } else {
                self.ensure_history_loaded();
            }
        }
    }

    fn on_sessions(&mut self, sessions: Vec<SessionInfo>) {
        for s in &sessions {
            if let Some(v) = self.views.get_mut(&s.id) {
                // Keep our view's info fresh (status, name, title, model, context).
                v.set_info(s.clone());
            }
        }
        let live_changed = self.live.len() != sessions.len() || {
            let prev: BTreeMap<&str, (&str, bool)> = self
                .live
                .iter()
                .map(|s| (s.id.as_str(), (s.name.as_str(), s.live)))
                .collect();
            let next: BTreeMap<&str, (&str, bool)> = sessions
                .iter()
                .map(|s| (s.id.as_str(), (s.name.as_str(), s.live)))
                .collect();
            prev != next
        };
        self.live = sessions;
        self.resolve_deferred_views();
        if let Some(zoom_sid) = self.watch.zoom.clone()
            && !self.live.iter().any(|s| s.live && s.id == zoom_sid)
        {
            self.watch.zoom = None;
            self.clear_selection();
            self.clear_scrub();
        }
        if live_changed && !self.readonly {
            self.invalidate_resolved_sessions();
            if self.history_loaded {
                self.request_resolve_sessions_for_loaded_views();
            }
        }
        self.sync_watch();
        self.refresh_session_dialog();
    }

    /// Background sessions shown in split view (excluding the current foreground session),
    /// filtered by the direct-parent filter pill (`watch.filter`) and grouped by task tree
    /// ([`crate::ui::split::order_tiles`]).
    pub fn tile_ids(&self) -> Vec<String> {
        let tiles: Vec<&SessionInfo> = self
            .live
            .iter()
            .filter(|s| {
                s.live
                    && (self.readonly || s.attached == 0)
                    && self.current.as_deref() != Some(s.id.as_str())
                    && self.matches_watch_filter(s)
            })
            .collect();
        crate::ui::split::order_tiles(&tiles, &self.live, &self.history_list)
            .into_iter()
            .map(|s| s.id.clone())
            .collect()
    }

    fn matches_watch_filter(&self, s: &SessionInfo) -> bool {
        let pid = s.parent.as_deref().filter(|p| !p.is_empty());
        match &self.watch.filter {
            CreatorFilter::All => true,
            CreatorFilter::UserCreated => pid.is_none(),
            CreatorFilter::ByCreator { id, .. } => pid == Some(id.as_str()),
        }
    }
    /// In watch mode: watch-attach new background sessions, drop ones that left.
    pub fn sync_watch(&mut self) {
        if !self.connected {
            return;
        }
        let want = self.mode == Mode::Watch;
        if want != self.watch.subscribed {
            self.watch.subscribed = want;
            self.send(Request::WatchAll { enabled: want });
        }
        let mut tiles: HashSet<String> = if self.mode == Mode::Watch {
            if !self.readonly {
                self.ensure_history_loaded();
            }
            self.tile_ids().into_iter().collect()
        } else {
            HashSet::new()
        };
        if self.mode == Mode::Watch
            && let Some(z) = &self.watch.zoom
            && self.live.iter().any(|s| s.live && s.id == *z)
        {
            tiles.insert(z.clone());
        }
        for sid in &tiles {
            if !self.views.contains_key(sid) && !self.attaching.contains(sid) {
                if let Some(info) = self.live.iter().find(|s| &s.id == sid).cloned() {
                    let window_size = self.message_window_size;
                    self.views.insert(
                        sid.clone(),
                        SessionView::new(info, false).with_message_window_size(window_size),
                    );
                }
                self.send_attach(sid.clone(), false);
            }
        }
        let drop: Vec<String> = self
            .views
            .iter()
            .filter(|(k, v)| {
                !v.foreground && !tiles.contains(*k) && self.current.as_deref() != Some(k.as_str())
            })
            .map(|(k, _)| k.clone())
            .collect();
        for sid in drop {
            self.views.remove(&sid);
            self.watch.inputs.remove(&sid);
            self.watch.shell_modes.remove(&sid);
            if self.watch.drag_tile.as_deref() == Some(sid.as_str()) {
                self.watch.drag_tile = None;
            }
            if self.watch.scrub_tile.as_deref() == Some(sid.as_str()) {
                self.watch.scrub_tile = None;
            }
            self.client.notify(Request::Detach { session_id: sid });
        }
        // No automatic focus: only drop it when the focused session left the split view.
        if let Some(f) = &self.watch.focus
            && !tiles.contains(f)
        {
            self.set_watch_focus(None);
        }
    }

    // -----------------------------------------------------------------------
    // Restore offer
    // -----------------------------------------------------------------------

    /// Whether `sid` is one of the sessions the backend currently offers to restore.
    fn restore_is_offered(&self, sid: &str) -> bool {
        self.restore_offer
            .as_ref()
            .is_some_and(|o| o.sessions.iter().any(|c| c.info.id == sid))
    }

    /// `/restore`: bring back the offered sessions; `/restore ignore` leaves them in history.
    fn run_restore_command(&mut self, args: &str) {
        if self.restore_offer.is_none() {
            self.toasts.warn("Nothing to restore.");
            return;
        }
        match args.to_ascii_lowercase().as_str() {
            "" => self.answer_restore(true),
            "ignore" => self.answer_restore(false),
            _ => self.toasts.warn("Usage: /restore [ignore]"),
        }
    }

    pub(crate) fn answer_restore(&mut self, accept: bool) {
        self.req(Request::AnswerRestore { accept }, Pending::AnswerRestore);
    }

    /// After a reconnection nothing attaches before the session list says which sessions are
    /// still live: one that another client let go of meanwhile (offer ignored, session closed)
    /// must not be loaded back. Views of offered sessions also wait for the answer, and the run
    /// the backend was on when it stopped is over for them.
    fn defer_views_for_reconnect(&mut self) {
        self.restore_deferred = self
            .views
            .iter()
            .map(|(k, v)| (k.clone(), v.foreground))
            .collect();
        let offered: Vec<String> = self
            .restore_deferred
            .iter()
            .filter(|(sid, _)| self.restore_is_offered(sid))
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in &offered {
            self.clear_run_state(sid);
        }
    }

    /// A view of an offered session keeps what was loaded, but the run the backend was on when
    /// it stopped is over: a pending request would raise a modal nothing can answer while the
    /// session is not live, and the busy state is not the restored session's. The snapshot
    /// after the restore brings back what still applies.
    fn clear_run_state(&mut self, sid: &str) {
        let Some(v) = self.views.get_mut(sid) else {
            return;
        };
        let mut pending: Vec<String> = v.permissions.iter().map(|p| p.call_id.clone()).collect();
        pending.extend(v.questions.iter().map(|q| q.call_id.clone()));
        v.permissions.clear();
        v.questions.clear();
        v.queued.clear();
        v.info.status = SessionStatus::Idle;
        v.busy_since = None;
        if self
            .perm
            .as_ref()
            .is_some_and(|p| pending.contains(&p.call_id))
        {
            self.perm = None;
        }
        if self
            .question
            .as_ref()
            .is_some_and(|q| pending.contains(&q.call_id))
        {
            self.question = None;
        }
    }

    /// The session list after a reconnection settles the views that waited for it: a session
    /// that is live attaches again, one still offered keeps waiting for the answer, any other
    /// one (ignored, closed by another client) closes its view and stays in history.
    fn resolve_deferred_views(&mut self) {
        for (sid, fg) in std::mem::take(&mut self.restore_deferred) {
            // Detached while the list was pending: nothing left to resolve.
            if !self.views.contains_key(&sid) {
                continue;
            }
            let live = self.live.iter().any(|s| s.id == sid && s.live);
            if self.restore_is_offered(&sid) {
                self.restore_deferred.push((sid, fg));
            } else if live {
                self.send_attach(sid, fg);
            } else {
                self.close_view(&sid);
            }
        }
    }

    /// The offer changed. A replacement offer is only shown; otherwise the offer was answered
    /// or dropped: deferred views of `restored_ids` attach now, the other offered ones close.
    fn on_restore_offer(&mut self, offer: Option<RestoreOffer>, restored_ids: Vec<String>) {
        // Only the replaced offer knows which session a frontend last looked at.
        let previous = self.restore_offer.take();
        self.restore_offer = offer;
        if self.restore_offer.is_some() {
            return;
        }
        for (sid, fg) in std::mem::take(&mut self.restore_deferred) {
            // Detached while the offer was pending: nothing left to resolve.
            if !self.views.contains_key(&sid) {
                continue;
            }
            let was_offered = previous
                .as_ref()
                .is_some_and(|o| o.sessions.iter().any(|c| c.info.id == sid));
            if !was_offered {
                // Not the offer's business: the session list settles it.
                self.restore_deferred.push((sid, fg));
            } else if restored_ids.contains(&sid) {
                self.send_attach(sid, fg);
            } else {
                self.close_view(&sid);
            }
        }
        // A client without a view of its own opens the session a frontend last looked at.
        let viewed = previous.and_then(|o| o.viewed);
        let viewed = viewed.filter(|sid| restored_ids.contains(sid));
        if self.mode == Mode::Chat
            && self.current.is_none()
            && let Some(sid) = viewed
        {
            self.attach_fg(&sid);
        }
    }

    /// Closes the view of `sid` without touching the session, which stays in history.
    fn close_view(&mut self, sid: &str) {
        self.watch.inputs.remove(sid);
        self.watch.shell_modes.remove(sid);
        if self.current.as_deref() == Some(sid) {
            self.perm = None;
            self.question = None;
            self.leave_closed_session(sid);
            return;
        }
        self.views.remove(sid);
        if self.watch.drag_tile.as_deref() == Some(sid) {
            self.watch.drag_tile = None;
        }
        if self.watch.scrub_tile.as_deref() == Some(sid) {
            self.watch.scrub_tile = None;
        }
    }

    /// `AnswerRestore` reply. The sessions come back through the `RestoreOffer` frame, so
    /// only the ones that failed need a word.
    fn on_answer_restore_response(&mut self, result: &Value) {
        let failed = match parse_field::<Vec<RestoreFailure>>(result, "failed") {
            Ok(failed) => failed,
            Err(e) => {
                self.toasts
                    .error(format!("Malformed answer_restore response: {e}"));
                return;
            }
        };
        if failed.is_empty() {
            return;
        }
        let n = failed.len();
        let details = failed
            .iter()
            .map(|f| format!("{}: {}", f.name, f.error))
            .collect::<Vec<_>>()
            .join("; ");
        let plural = if n == 1 { "" } else { "s" };
        let msg = format!("{n} session{plural} could not be restored: {details}");
        self.toasts
            .error(text::truncate(&msg, TOAST_ERROR_MAX_CHARS));
    }

    // -----------------------------------------------------------------------
    // Session actions
    // -----------------------------------------------------------------------

    /// Attach `sid` as foreground and make it current (detaching the previous one).
    pub fn attach_fg(&mut self, sid: &str) {
        self.attach_fg_with_goal(sid, None);
    }

    fn attach_fg_with_goal(&mut self, sid: &str, goal: Option<GoalUpdate>) {
        if self.readonly {
            return;
        }
        if let Some(old) = self.current.clone()
            && old != sid
        {
            self.views.remove(&old);
            self.client.notify(Request::Detach { session_id: old });
        }
        if self.current.as_deref() != Some(sid) {
            self.sidebar_scroll = 0;
        }
        self.current = Some(sid.to_string());
        self.mode = Mode::Chat;
        let info = self
            .views
            .get(sid)
            .map(|v| v.info.clone())
            .or_else(|| {
                self.live
                    .iter()
                    .chain(self.history_list.iter())
                    .find(|s| s.id == sid)
                    .cloned()
            })
            .unwrap_or_else(|| placeholder_info(sid, &self.cwd));
        let window_size = self.message_window_size;
        let v = self
            .views
            .entry(sid.to_string())
            .or_insert_with(|| SessionView::new(info, true).with_message_window_size(window_size));
        v.set_message_window_size(window_size);
        v.foreground = true;
        v.chat.scroll_to_bottom(false);
        self.send_attach_with_goal(sid.to_string(), true, goal);
        self.perm = None;
        self.question = None;
        self.exit_shell_mode();
        self.clear_selection();
        self.clear_scrub();
    }

    /// Detaches from the current foreground session and returns to `current = None`.
    pub fn detach_current(&mut self) {
        if self.readonly {
            return;
        }
        let Some(sid) = self.current.take() else {
            self.toasts.info("No active session");
            return;
        };
        self.views.remove(&sid);
        if let Some(info) = self.live.iter_mut().find(|s| s.id == sid) {
            info.attached = info.attached.saturating_sub(1);
        }
        if self.connected {
            self.client.notify(Request::Detach { session_id: sid });
        }
        self.perm = None;
        self.question = None;
        self.exit_shell_mode();
        self.clear_selection();
        self.clear_scrub();
        self.sync_watch();
        self.refresh_session_dialog();
    }

    pub fn create_session(&mut self, post: Option<PostCreate>) {
        if self.readonly {
            return;
        }
        let model = self.effective_draft_model_for_create();
        let goal = self.draft.goal.take().filter(|g| !g.is_empty());
        self.req(
            Request::CreateSession {
                cwd: self.cwd.clone(),
                agent: self.draft.agent.clone(),
                model,
                name: None,
                goal,
            },
            Pending::Created { post },
        );
    }

    pub fn send_prompt(&mut self, sid: &str, text: String, images: Vec<ImageData>) {
        if self.readonly {
            return;
        }
        // A view still waiting for the restore offer attaches first, like the startup prompt
        // does after `attach_fg`: loading the session dismisses the offer on the backend.
        let deferred = self.restore_deferred.iter().any(|(d, _)| d == sid);
        if deferred && self.connected {
            self.send_attach(sid.to_string(), true);
        }
        let mut key = None;
        if let Some(v) = self.views.get_mut(sid) {
            if v.is_busy() {
                let q = Queued::new(text.clone(), images.clone());
                key = Some(q.key);
                v.queued.push(q);
            }
            v.error = None;
            v.chat.scroll_to_bottom(true);
        }
        let p = Pending::Prompt {
            sid: sid.to_string(),
            text: text.clone(),
            images: images.clone(),
            key,
        };
        self.req(
            Request::Prompt {
                session_id: sid.to_string(),
                text,
                images,
            },
            p,
        );
    }

    /// `Prompt` response: binds the queued row to the server message id (or shows a row when the
    /// server queued a prompt we sent as idle). A delete clicked meanwhile is sent now.
    fn on_prompt_sent(
        &mut self,
        sid: &str,
        text: String,
        images: Vec<ImageData>,
        key: Option<u64>,
        result: &Value,
    ) {
        let queued = flag_of(result, "queued");
        // Older backends don't return the id: rows are then matched by text only.
        let Some(id) = result
            .get("message_id")
            .and_then(Value::as_str)
            .map(String::from)
        else {
            return;
        };
        let Some(v) = self.views.get_mut(sid) else {
            return;
        };
        if !queued || v.find(&id).is_some() {
            // Delivered right away (or already appended).
            v.queued.retain(|q| Some(q.key) != key);
            return;
        }
        // Listed under another row already (snapshot after a re-attach): keep that row.
        let listed_elsewhere = v
            .queued
            .iter()
            .any(|q| q.id.as_deref() == Some(id.as_str()) && Some(q.key) != key);
        if listed_elsewhere {
            let mut removing = false;
            if let Some(i) = key.and_then(|k| v.queued.iter().position(|q| q.key == k)) {
                removing = v.queued.remove(i).removing;
            }
            let listed = v
                .queued
                .iter()
                .find(|q| q.id.as_deref() == Some(id.as_str()))
                .map(|q| q.key);
            if removing && let Some(k) = listed {
                self.unqueue(sid, k);
            }
            return;
        }
        let q = match key.and_then(|k| v.queued.iter().position(|q| q.key == k)) {
            Some(i) => &mut v.queued[i],
            None => {
                v.queued.push(Queued::new(text, images));
                v.queued.last_mut().expect("just pushed")
            }
        };
        q.id = Some(id);
        if q.removing {
            let key = q.key;
            q.removing = false;
            self.unqueue(sid, key);
        }
    }

    /// Puts a withdrawn / undone prompt back into the input box (the focused tile's input in
    /// split view): fills it when empty, otherwise appends after a blank line.
    fn restore_prompt(&mut self, sid: &str, text: &str, images: Vec<(ImageData, Option<String>)>) {
        let editor = if self.mode == Mode::Watch {
            self.watch.inputs.entry(sid.to_string()).or_default()
        } else {
            &mut self.editor
        };
        editor.restore(text, images);
        if self.mode == Mode::Chat {
            self.ac = None;
        }
    }

    /// ✕ on a queued prompt: withdraw it from the server queue before it is sent.
    pub fn unqueue(&mut self, sid: &str, key: u64) {
        if self.readonly {
            return;
        }
        if !self.connected {
            self.toasts.warn(NOT_CONNECTED);
            return;
        }
        let Some(q) = self.views.get_mut(sid).and_then(|v| v.queued_mut(key)) else {
            return;
        };
        if q.removing || q.from.is_some() {
            return;
        }
        q.removing = true;
        // Without an id yet, the request goes out when the `Prompt` response arrives.
        if let Some(id) = q.id.clone() {
            self.req(
                Request::RemoveQueued {
                    session_id: sid.to_string(),
                    message_id: id,
                },
                Pending::Unqueue {
                    sid: sid.to_string(),
                    key,
                },
            );
        }
    }

    /// Sends to the current session, creating one if needed.
    fn submit_prompt_text(&mut self, text: String, images: Vec<ImageData>) {
        // Typed before the first connection: becomes the startup prompt.
        let before_first_connect = !self.ever_connected;
        if before_first_connect
            && let Some(plan) = self.init.as_mut()
            && images.is_empty()
        {
            match &mut plan.prompt {
                Some(p) => {
                    p.push_str("\n\n");
                    p.push_str(&text);
                }
                None => plan.prompt = Some(text),
            }
            self.toasts.info("Will send once connected");
            return;
        }
        match self.current.clone() {
            Some(sid) if self.views.get(&sid).is_some_and(|v| !v.closed) => {
                self.send_prompt(&sid, text, images)
            }
            _ => self.create_session(Some(PostCreate::Prompt(text, images))),
        }
    }

    pub fn abort(&mut self, sid: &str) {
        if self.readonly {
            return;
        }
        self.send(Request::Abort {
            session_id: sid.to_string(),
        });
    }

    pub fn reply_permission(&mut self, sid: &str, call_id: &str, allow: bool, always: bool) {
        if self.readonly {
            return;
        }
        self.req(
            Request::PermissionReply {
                session_id: sid.to_string(),
                call_id: call_id.to_string(),
                allow,
                always,
            },
            Pending::Permission,
        );
        if let Some(v) = self.views.get_mut(sid) {
            v.permissions.retain(|p| p.call_id != call_id);
        }
        self.perm = None;
    }

    /// The permission request to show (current session first, then watched tiles).
    pub fn active_permission(&self) -> Option<(String, ref_proto::PermissionRequest, usize)> {
        let order = self.modal_order();
        let total: usize = order
            .iter()
            .filter_map(|k| self.views.get(*k))
            .map(|v| v.permissions.len())
            .sum();
        for k in order {
            if let Some(v) = self.views.get(k)
                && let Some(p) = v.permissions.first()
            {
                return Some((k.clone(), p.clone(), total - 1));
            }
        }
        None
    }

    /// Answers a question (`None`: dismiss). The dialog stays until the backend has accepted
    /// the reply, so a refused answer can be corrected.
    pub fn reply_question(&mut self, sid: &str, call_id: &str, answers: Option<Vec<Vec<String>>>) {
        if self.readonly {
            return;
        }
        if !self.connected {
            self.toasts.warn(NOT_CONNECTED);
            return;
        }
        if let Some(q) = self.question.as_mut() {
            q.submitting = true;
        }
        self.req(
            Request::QuestionReply {
                session_id: sid.to_string(),
                call_id: call_id.to_string(),
                answers,
            },
            Pending::Question {
                sid: sid.to_string(),
                call_id: call_id.to_string(),
            },
        );
    }

    fn close_question(&mut self, sid: &str, call_id: &str) {
        if let Some(v) = self.views.get_mut(sid) {
            v.questions.retain(|q| q.call_id != call_id);
        }
        if self.question.as_ref().is_some_and(|q| q.call_id == call_id) {
            self.question = None;
        }
    }

    /// The question to show: like the permission request, current session first.
    pub fn active_question(&self) -> Option<(String, ref_proto::QuestionRequest)> {
        let order = self.modal_order();
        order.into_iter().find_map(|k| {
            let q = self.views.get(k)?.questions.first()?;
            Some((k.clone(), q.clone()))
        })
    }

    /// Sessions whose modals may be shown, in the order they are tried.
    fn modal_order(&self) -> Vec<&String> {
        let mut order: Vec<&String> = Vec::new();
        if self.mode == Mode::Watch
            && let Some(z) = &self.watch.zoom
        {
            order.push(z);
            return order;
        }
        if let Some(c) = &self.current
            && self.mode == Mode::Chat
        {
            order.push(c);
        }
        if self.mode == Mode::Watch {
            if let Some(f) = &self.watch.focus {
                order.push(f);
            }
            for (k, _) in &self.watch.tiles {
                order.push(k);
            }
            // The current session (hidden while the split view is shown) may not be a tile.
            if let Some(c) = &self.current
                && !order.contains(&c)
            {
                order.push(c);
            }
        }
        order
    }

    pub fn copy_text(&mut self, t: &str, what: &str) {
        let n = t.chars().count();
        if n == 0 {
            self.toasts.warn("Nothing to copy");
            return;
        }
        match crate::clipboard::copy(t) {
            Ok(crate::clipboard::CopyOutcome::Native) => {
                self.toasts.info(format!("Copied {what} ({n} chars)"));
            }
            Ok(crate::clipboard::CopyOutcome::Osc52Only) => {
                self.toasts.info("Copied via terminal (OSC 52)");
            }
            Err(e) => {
                self.toasts.error(format!("Copy failed: {e}"));
            }
        }
    }

    pub fn copy_message(&mut self, sid: &str, msg: &str) {
        let raw = self
            .views
            .get(sid)
            .and_then(|v| v.find(msg).and_then(|i| v.message_at(i)))
            .map(ref_proto::Message::raw_text);
        match raw {
            Some(r) if !r.is_empty() => self.copy_text(&r, "raw message"),
            Some(_) => self.toasts.warn("Message has no text"),
            None => {}
        }
    }

    /// Copies the active selection, if any. Returns true when something was copied.
    pub fn copy_selection(&mut self) -> bool {
        let owner = self.sel_owner.clone();
        let t = owner
            .as_ref()
            .and_then(|o| self.views.get(o))
            .and_then(|v| v.chat.selected_text());
        if let Some(t) = t {
            self.copy_text(&t, "selection");
            if let Some(v) = owner.and_then(|o| self.views.get_mut(&o)) {
                v.chat.sel = None;
                v.chat.drag_edge = 0;
            }
            self.sel_owner = None;
            self.watch.drag_tile = None;
            return true;
        }
        if let Some(t) = self.active_editor().and_then(|e| e.selected_text()) {
            self.copy_text(&t, "selection");
            if let Some(ed) = self.active_editor_mut() {
                ed.select_mode(false);
            }
            return true;
        }
        false
    }

    pub fn has_selection(&self) -> bool {
        self.sel_owner
            .as_ref()
            .and_then(|o| self.views.get(o))
            .is_some_and(|v| v.chat.has_selection())
    }

    pub fn clear_selection(&mut self) {
        if let Some(sid) = self.watch.drag_tile.take()
            && let Some(v) = self.views.get_mut(&sid)
        {
            v.chat.sel = None;
            v.chat.drag_edge = 0;
        }
        if let Some(v) = self.sel_owner.take().and_then(|o| self.views.get_mut(&o)) {
            v.chat.sel = None;
            v.chat.drag_edge = 0;
        }
    }

    pub fn clear_scrub(&mut self) {
        self.watch.scrub_tile = None;
        for v in self.views.values_mut() {
            v.chat.scrubbing = false;
            v.chat.scrub_target = None;
        }
    }
    fn toggle_details(&mut self) {
        self.details = !self.details;
        self.reset_toggles();
        self.toasts.info(if self.details {
            "Tool details expanded"
        } else {
            "Tool details collapsed"
        });
    }

    fn toggle_thinking(&mut self) {
        self.thinking = !self.thinking;
        self.reset_toggles();
        self.toasts.info(if self.thinking {
            "Thinking expanded"
        } else {
            "Thinking collapsed"
        });
    }

    fn reset_toggles(&mut self) {
        for v in self.views.values_mut() {
            v.chat.toggled.clear();
        }
    }

    pub fn effective_draft_agent(&self) -> String {
        self.draft
            .agent
            .clone()
            .or_else(|| self.config.as_ref().map(|c| c.default_agent.clone()))
            .unwrap_or_default()
    }

    pub fn effective_draft_model(&self) -> Option<ModelRef> {
        let mut base = self.draft.model.clone().or_else(|| {
            let agent_name = self.effective_draft_agent();
            self.agents()
                .iter()
                .find(|a| a.name == agent_name)
                .and_then(|a| a.model.clone())
                .or_else(|| self.models().first().map(|m| m.model_ref(None)))
        })?;
        if let Some(var) = &self.draft.variant {
            base.variant = (!var.is_empty()).then(|| var.clone());
        }
        Some(base)
    }

    pub(crate) fn effective_draft_model_for_create(&self) -> Option<ModelRef> {
        if let Some(mut m) = self.draft.model.clone() {
            if let Some(var) = &self.draft.variant {
                m.variant = (!var.is_empty()).then(|| var.clone());
            }
            return Some(m);
        }
        let var = self.draft.variant.as_deref()?;
        let mut m = self.effective_draft_model()?;
        m.variant = (!var.is_empty()).then(|| var.to_string());
        Some(m)
    }

    pub fn cycle_agent(&mut self, dir: i32) {
        if self.readonly {
            return;
        }
        let agents: Vec<String> = self.agents().iter().map(|a| a.name.clone()).collect();
        if agents.is_empty() {
            return;
        }
        let target_sid = self.active_target_session();
        let cur = match target_sid.as_deref().and_then(|id| self.views.get(id)) {
            Some(v) => v.info.agent.clone(),
            None => self.effective_draft_agent(),
        };
        let i = agents
            .iter()
            .position(|a| *a == cur)
            .map(|i| i as i32)
            .unwrap_or(-1);
        let n = agents.len() as i32;
        let next = agents[((i + dir).rem_euclid(n)) as usize].clone();
        self.apply_agent(target_sid.as_deref(), &next, false);
    }

    pub fn cycle_variant(&mut self) {
        if self.readonly {
            return;
        }
        if let Some(sid) = self.active_target_session() {
            self.req(
                Request::SetVariant {
                    session_id: sid,
                    variant: None,
                },
                Pending::Variant,
            );
            return;
        }
        let Some(m) = self.effective_draft_model() else {
            return;
        };
        let variants = find_model(self.models(), &m)
            .map(|x| x.variants.clone())
            .unwrap_or_default();
        if variants.is_empty() {
            self.toasts.info("This model has no variants");
            return;
        }
        let cur = m.variant.as_deref();
        let pos = cur.and_then(|v| variants.iter().position(|x| x == v));
        let next = match pos {
            None => variants.first().cloned(),
            Some(i) if i + 1 < variants.len() => Some(variants[i + 1].clone()),
            Some(_) => None,
        };
        self.apply_draft_variant(next);
    }

    fn apply_draft_variant(&mut self, next: Option<String>) {
        let label = next.as_deref().unwrap_or("default").to_string();
        if let Some(m) = self.draft.model.as_mut() {
            m.variant = next.clone();
        }
        self.draft.variant = Some(next.unwrap_or_default());
        self.toasts.info(format!("Variant: {label}"));
    }

    // -----------------------------------------------------------------------
    // Dialogs
    // -----------------------------------------------------------------------

    pub fn open_palette(&mut self) {
        if self.readonly {
            return;
        }
        let target_sid = self.active_target_session();
        let mut items: Vec<Item> = COMMANDS
            .iter()
            .map(|c| Item {
                key: c.name.into(),
                title: c.desc.into(),
                desc: format!("/{}", c.name),
                right: c.key.into(),
                keywords: c.aliases.join(" "),
                ..Default::default()
            })
            .collect();
        if let Some(cfg) = &self.config {
            for c in &cfg.commands {
                items.push(Item {
                    key: format!("{SERVER_COMMAND_KEY_PREFIX}{}", c.name),
                    title: if c.description.is_empty() {
                        format!("/{}", c.name)
                    } else {
                        c.description.clone()
                    },
                    desc: format!("/{}", c.name),
                    right: c.source.clone(),
                    section: "Custom commands".into(),
                    ..Default::default()
                });
            }
        }
        for it in items.iter_mut().filter(|i| i.section.is_empty()) {
            it.section = "Commands".into();
        }
        self.dialog = Some(Dialog::List(
            ListDialog::new(Kind::Palette, "Commands", items).for_session(target_sid),
        ));
    }

    pub fn open_sessions(&mut self) {
        self.open_sessions_filtered(None);
    }

    fn has_history_inflight(&self) -> bool {
        self.pending.values().any(|p| {
            matches!(
                p,
                Pending::HistoryDialog { .. }
                    | Pending::HistoryBg
                    | Pending::SwitchSession { .. }
                    | Pending::PinSession { .. }
            )
        })
    }

    fn has_history_dialog_inflight(&self) -> bool {
        self.pending
            .values()
            .any(|p| matches!(p, Pending::HistoryDialog { .. }))
    }

    fn on_history_dialog_response(
        &mut self,
        result: &Value,
        creator: Option<String>,
        query: Option<String>,
        offset: usize,
        append: bool,
        generation: u64,
    ) {
        let s = match sessions_of(result) {
            Ok(s) => s,
            Err(e) => {
                self.toasts
                    .error(format!("Malformed history response: {e}"));
                return;
            }
        };
        if generation != self.history_dialog_gen
            || self.session_dialog_filter() != Some((creator.clone(), query.clone()))
        {
            return;
        }
        let total = history_total_of(result, offset, s.len());
        if append {
            if let Some(cache) = &mut self.history_filtered
                && cache.creator == creator
                && cache.query == query
            {
                cache.total = total;
                append_unique_sessions(&mut cache.sessions, s.clone());
            }
        } else {
            self.history_filtered = Some(FilteredHistoryCache {
                creator: creator.clone(),
                query: query.clone(),
                sessions: s.clone(),
                total,
            });
        }
        if creator.is_none() && query.is_none() {
            upsert_unique_sessions(&mut self.history_list, s);
        }
        self.refresh_session_dialog();
    }

    fn session_dialog_filter(&self) -> Option<(Option<String>, Option<String>)> {
        let Some(Dialog::List(d)) = self.dialog.as_ref() else {
            return None;
        };
        if d.kind != Kind::Sessions {
            return None;
        }
        let creator = match &d.creator_filter {
            CreatorFilter::All => None,
            CreatorFilter::UserCreated => Some(CREATOR_USER.to_string()),
            CreatorFilter::ByCreator { id, .. } => Some(id.clone()),
        };
        let q = d.filter.text.trim();
        let query = (!q.is_empty()).then(|| q.to_string());
        Some((creator, query))
    }

    pub fn request_sessions_history(&mut self) {
        let Some((creator, query)) = self.session_dialog_filter() else {
            return;
        };
        self.sessions_due = None;
        self.history_dialog_gen = self.history_dialog_gen.wrapping_add(1);
        let generation = self.history_dialog_gen;
        self.history_inflight = true;
        self.history_page_inflight = true;
        self.req(
            Request::ListHistory {
                cwd: None,
                limit: Some(HISTORY_PAGE_SIZE),
                offset: None,
                exclude_live: Some(true),
                creator: creator.clone(),
                query: query.clone(),
            },
            Pending::HistoryDialog {
                creator,
                query,
                offset: 0,
                append: false,
                generation,
            },
        );
    }

    fn active_dialog_history_counts(
        &self,
        creator: &Option<String>,
        query: &Option<String>,
    ) -> (usize, usize) {
        if let Some(cache) = &self.history_filtered
            && &cache.creator == creator
            && &cache.query == query
        {
            (cache.sessions.len(), cache.total)
        } else {
            (0, 0)
        }
    }

    pub fn maybe_load_more_sessions(&mut self) {
        let Some((creator, query)) = self.session_dialog_filter() else {
            return;
        };
        if !self.connected
            || self.sessions_due.is_some()
            || self.history_page_inflight
            || self.has_history_dialog_inflight()
        {
            return;
        }
        let Some(Dialog::List(d)) = self.dialog.as_ref() else {
            return;
        };
        let vis_len = d.visible_len();
        if vis_len == 0 || vis_len.saturating_sub(d.sel + 1) > HISTORY_PREFETCH_THRESHOLD {
            return;
        }
        let (loaded, total) = self.active_dialog_history_counts(&creator, &query);
        if loaded >= total {
            return;
        }
        self.history_inflight = true;
        self.history_page_inflight = true;
        self.req(
            Request::ListHistory {
                cwd: None,
                limit: Some(HISTORY_PAGE_SIZE),
                offset: Some(loaded),
                exclude_live: Some(true),
                creator: creator.clone(),
                query: query.clone(),
            },
            Pending::HistoryDialog {
                creator,
                query,
                offset: loaded,
                append: true,
                generation: self.history_dialog_gen,
            },
        );
    }

    pub fn cycle_dialog_creator_filter(&mut self) {
        let is_sessions = {
            let Some(Dialog::List(d)) = self.dialog.as_mut() else {
                return;
            };
            d.cycle_creator_filter();
            d.kind == Kind::Sessions
        };
        if is_sessions {
            if self.history_filtered.is_some() {
                self.history_filtered = None;
                self.refresh_session_dialog();
            }
            self.request_sessions_history();
        }
    }

    pub fn on_sessions_filter_edited(&mut self, text_changed: bool) {
        if let Some(Dialog::List(d)) = self.dialog.as_mut() {
            d.refilter();
        }
        if !text_changed {
            return;
        }
        let Some(filter) = self.session_dialog_filter() else {
            return;
        };
        let keep_filtered = self.history_filtered.as_ref().is_some_and(|cache| {
            filter != (None, None)
                && cache.creator == filter.0
                && cache.query.as_deref().is_none_or(|prev| {
                    let prev_l = prev.to_lowercase();
                    filter
                        .1
                        .as_deref()
                        .is_some_and(|q| q.to_lowercase().contains(&prev_l))
                })
        });
        if !keep_filtered && self.history_filtered.take().is_some() {
            self.refresh_session_dialog();
        }
        self.sessions_due = Some(Instant::now() + HISTORY_QUERY_DEBOUNCE);
    }

    pub fn open_sessions_filtered(&mut self, initial_filter: Option<&str>) {
        if self.readonly {
            return;
        }
        self.history_filtered = None;
        self.sessions_due = None;
        let mut d = ListDialog::new(Kind::Sessions, "Sessions", Vec::new())
            .with_hint("enter open · tab filter · ctrl+k pin · ctrl+d close/delete · esc");
        if let Some(q) = initial_filter.filter(|q| !q.is_empty()) {
            d.filter.set_text(q);
        }
        self.dialog = Some(Dialog::List(d));
        self.refresh_session_dialog();
        if initial_filter.is_none_or(str::is_empty)
            && let Some(c) = &self.current
            && let Some(Dialog::List(d)) = self.dialog.as_mut()
        {
            d.select_key(&live_key(c));
        }
        self.request_sessions_history();
        self.req(Request::ListSessions, Pending::LiveList);
    }

    fn active_dialog_history(&self) -> &[SessionInfo] {
        let Some((cur_creator, cur_query)) = self.session_dialog_filter() else {
            return &self.history_list;
        };
        if let Some(cache) = &self.history_filtered
            && cache.creator == cur_creator
            && cache.query.as_deref().is_none_or(|prev| {
                let prev_l = prev.to_lowercase();
                cur_query
                    .as_deref()
                    .is_some_and(|q| q.to_lowercase().contains(&prev_l))
            })
        {
            return &cache.sessions;
        }
        &self.history_list
    }

    fn refresh_session_dialog(&mut self) {
        let elsewhere: HashSet<String> = self
            .live
            .iter()
            .filter(|s| self.attached_elsewhere(&s.id))
            .map(|s| s.id.clone())
            .collect();
        let active_history_owned = self.active_dialog_history().to_vec();
        let extra_history_owned = self
            .history_filtered
            .as_ref()
            .map(|cache| cache.sessions.clone())
            .unwrap_or_default();
        let Some(Dialog::List(d)) = self.dialog.as_mut() else {
            return;
        };
        if d.kind != Kind::Sessions && d.kind != Kind::CloseSessions {
            return;
        }
        let close_only = d.kind == Kind::CloseSessions;
        let now = ref_proto::now_ms();
        // Field-level helpers keep `self.dialog` mutably borrowed alongside.
        let models = config_models(&self.config);
        let agents = config_agents(&self.config);
        let creator_of = |parent: Option<&str>| -> Option<(String, String, String, String)> {
            let pid = parent.filter(|p| !p.is_empty())?;
            let info = self
                .live
                .iter()
                .chain(self.history_list.iter())
                .chain(extra_history_owned.iter())
                .find(|x| x.id == pid);
            let label = info
                .map(crate::util::session_label)
                .unwrap_or_else(|| pid.to_string());
            let name = info.map(|x| x.name.clone()).unwrap_or_default();
            let title = info.map(|x| text::one_line(&x.title)).unwrap_or_default();
            Some((pid.to_string(), label, name, title))
        };
        let mut items = Vec::new();
        let mut live: Vec<&SessionInfo> = self.live.iter().filter(|s| s.live).collect();
        live.sort_by_key(|s| {
            (
                std::cmp::Reverse(s.pinned_at.is_some()),
                std::cmp::Reverse(s.pinned_at.unwrap_or(0)),
                std::cmp::Reverse(s.updated_at),
            )
        });
        for s in &live {
            let current = self.current.as_deref() == Some(s.id.as_str());
            let model = find_model(models, &s.model)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| s.model.model.clone());
            let (badge, bc) = if elsewhere.contains(&s.id) {
                ("fg elsewhere", theme::WARNING)
            } else if s.attached > 0 {
                ("fg", theme::SUCCESS)
            } else {
                ("bg", theme::SECONDARY)
            };
            let desc = if current && close_only {
                "(current)".to_string()
            } else {
                String::new()
            };
            let creator_info = creator_of(s.parent.as_deref());
            let keywords = match &creator_info {
                Some((pid, _, cname, ctitle)) => {
                    format!(
                        "{} {} {} {} {} {} {}",
                        s.id, s.name, s.title, s.cwd, pid, cname, ctitle
                    )
                }
                None => format!("{} {} {} {}", s.id, s.name, s.title, s.cwd),
            };
            items.push(Item {
                key: live_key(&s.id),
                title: crate::util::session_label(s),
                desc,
                right: format!("{} · {} · {}", s.agent, model, text::tilde(&s.cwd)),
                section: "Live".into(),
                badge: Some((badge.into(), bc)),
                title_color: Some(theme::agent_color(agents, &s.agent)),
                marker: Some((
                    if current {
                        "●".into()
                    } else if s.status.is_idle() {
                        "○".into()
                    } else {
                        "◉".into()
                    },
                    if current {
                        theme::PRIMARY
                    } else {
                        theme::MUTED
                    },
                )),
                spinner: !s.status.is_idle() && !current,
                keywords,
                creator: creator_info.map(|(pid, clabel, _, _)| (pid, clabel)),
                pinned: s.pinned_at.is_some(),
            });
        }
        let live_ids: HashSet<&str> = live.iter().map(|s| s.id.as_str()).collect();
        let mut history: Vec<&SessionInfo> = if close_only {
            Vec::new()
        } else {
            active_history_owned
                .iter()
                .filter(|s| !live_ids.contains(s.id.as_str()))
                .collect()
        };
        history.sort_by(|a, b| {
            (
                std::cmp::Reverse(a.pinned_at.is_some()),
                std::cmp::Reverse(a.pinned_at.unwrap_or(0)),
                std::cmp::Reverse(a.closed_at.unwrap_or(a.updated_at)),
                std::cmp::Reverse(a.id.as_str()),
            )
                .cmp(&(
                    std::cmp::Reverse(b.pinned_at.is_some()),
                    std::cmp::Reverse(b.pinned_at.unwrap_or(0)),
                    std::cmp::Reverse(b.closed_at.unwrap_or(b.updated_at)),
                    std::cmp::Reverse(b.id.as_str()),
                ))
        });
        for s in history {
            let title = crate::util::session_label(s);
            let creator_info = creator_of(s.parent.as_deref());
            let keywords = match &creator_info {
                Some((pid, _, cname, ctitle)) => {
                    format!(
                        "{} {} {} {} {} {} {}",
                        s.id, s.name, s.title, s.cwd, pid, cname, ctitle
                    )
                }
                None => format!("{} {} {} {}", s.id, s.name, s.title, s.cwd),
            };
            items.push(Item {
                key: format!("{HISTORY_KEY_PREFIX}{}", s.id),
                title,
                desc: String::new(),
                right: format!(
                    "{} · {}",
                    text::tilde(&s.cwd),
                    text::fmt_ago(s.updated_at, now)
                ),
                section: "History".into(),
                keywords,
                creator: creator_info.map(|(pid, clabel, _, _)| (pid, clabel)),
                pinned: s.pinned_at.is_some(),
                ..Default::default()
            });
        }
        d.set_items(items);
    }
    #[cfg(test)]
    pub fn open_models(&mut self) {
        let sid = self.active_target_session();
        self.open_models_for(sid, None);
    }

    pub fn open_models_for(&mut self, target_sid: Option<String>, filter: Option<&str>) {
        if self.readonly {
            return;
        }
        let Some(cfg) = &self.config else { return };
        let cur = target_sid
            .as_deref()
            .and_then(|id| self.views.get(id))
            .or_else(|| self.cur())
            .map(|v| v.info.model.clone())
            .or_else(|| self.effective_draft_model());
        let items: Vec<Item> = cfg
            .models
            .iter()
            .map(|m| {
                let is_cur = cur
                    .as_ref()
                    .is_some_and(|c| c.provider == m.provider && c.model == m.id);
                let mut caps = Vec::new();
                if m.context > 0 {
                    caps.push(format!("{} ctx", text::fmt_tokens(m.context)));
                }
                if m.images {
                    caps.push("images".into());
                }
                if m.reasoning {
                    caps.push("reasoning".into());
                }
                Item {
                    key: format!("{}/{}", m.provider, m.id),
                    title: m.name.clone(),
                    desc: caps.join(text::SEPARATOR),
                    right: if m.variants.is_empty() {
                        String::new()
                    } else {
                        m.variants.join(" ")
                    },
                    section: if m.provider_name.is_empty() {
                        m.provider.clone()
                    } else {
                        m.provider_name.clone()
                    },
                    marker: Some(selected_marker(is_cur)),
                    keywords: format!("{} {}", m.provider, m.id),
                    ..Default::default()
                }
            })
            .collect();
        let title = if target_sid.is_some() {
            "Switch model · this session only"
        } else {
            "Select model · next session"
        };
        let mut d = ListDialog::new(Kind::Models, title, items).for_session(target_sid);
        if let Some(q) = filter.filter(|q| !q.is_empty()) {
            d.filter.set_text(q);
            d.refilter();
        } else if let Some(c) = cur {
            d.select_key(&c.key());
        }
        self.dialog = Some(Dialog::List(d));
    }

    fn open_agents_for(&mut self, target_sid: Option<String>, filter: Option<&str>) {
        if self.readonly {
            return;
        }
        let cur = target_sid
            .as_deref()
            .and_then(|id| self.views.get(id))
            .or_else(|| self.cur())
            .map(|v| v.info.agent.clone())
            .unwrap_or_else(|| self.effective_draft_agent());
        let agents = self.agents().to_vec();
        let items: Vec<Item> = agents
            .iter()
            .map(|a| Item {
                key: a.name.clone(),
                title: a.name.clone(),
                desc: text::one_line(&a.description),
                right: a.model.as_ref().map(|m| m.key()).unwrap_or_default(),
                title_color: Some(theme::agent_color(&agents, &a.name)),
                marker: Some(selected_marker(a.name == cur)),
                ..Default::default()
            })
            .collect();
        let mut d = ListDialog::new(Kind::Agents, "Switch agent", items).for_session(target_sid);
        if let Some(q) = filter.filter(|q| !q.is_empty()) {
            d.filter.set_text(q);
            d.refilter();
        } else {
            d.select_key(&cur);
        }
        self.dialog = Some(Dialog::List(d));
    }

    fn open_variants_for(&mut self, target_sid: Option<String>) {
        if self.readonly {
            return;
        }
        let m = target_sid
            .as_deref()
            .and_then(|id| self.views.get(id))
            .or_else(|| self.cur())
            .map(|v| v.info.model.clone())
            .or_else(|| self.effective_draft_model());
        let Some(m) = m else { return };
        let variants = find_model(self.models(), &m)
            .map(|x| x.variants.clone())
            .unwrap_or_default();
        if variants.is_empty() {
            self.toasts.info("This model has no variants");
            return;
        }
        let mut items = vec![Item {
            key: String::new(),
            title: "default".into(),
            marker: Some(selected_marker(m.variant.is_none())),
            ..Default::default()
        }];
        for x in variants {
            let is = m.variant.as_deref() == Some(x.as_str());
            items.push(Item {
                key: x.clone(),
                title: x,
                marker: Some(selected_marker(is)),
                ..Default::default()
            });
        }
        let mut d = ListDialog::new(Kind::Variants, "Model variant", items).for_session(target_sid);
        d.select_key(m.variant.as_deref().unwrap_or(""));
        self.dialog = Some(Dialog::List(d));
    }

    /// Opens the interactive `/cd` directory picker for `sid` (or draft cwd when `None`).
    pub fn open_cd(&mut self, sid: Option<&str>) {
        if self.readonly {
            return;
        }
        let base_cwd = self.cwd_of(sid);
        let initial = format_cd_dir(&base_cwd);
        let mut d = ListDialog::new(Kind::Cd, "Change working directory", Vec::new())
            .for_session(sid.map(str::to_string))
            .with_hint("↑↓ select · tab open dir · backspace up · enter confirm · esc");
        d.cd_base_cwd = base_cwd.clone();
        d.cd_resolved_dir = base_cwd;
        d.filter.set_text(&initial);
        self.dialog = Some(Dialog::List(d));
        self.refresh_cd_dialog();
    }

    /// Clears stale `cd_resolved_dir` after a filter edit in `Kind::Cd` and refreshes items.
    pub fn on_cd_filter_edited(&mut self) {
        if let Some(Dialog::List(d)) = self.dialog.as_mut()
            && d.kind == Kind::Cd
        {
            d.cd_resolved_dir.clear();
        }
        self.refresh_cd_dialog();
    }

    /// Updates `Kind::Cd` items from `DirCache` (or requests `ListDirs` without clearing items).
    pub fn refresh_cd_dialog(&mut self) {
        let (base_cwd, raw) = {
            let Some(Dialog::List(d)) = self.dialog.as_ref() else {
                return;
            };
            if d.kind != Kind::Cd {
                return;
            }
            (d.cd_base_cwd.clone(), d.filter.text.trim().to_string())
        };
        let sp = split_dir_query(&raw);
        let key = DirKey {
            cwd: base_cwd,
            path: sp.req_dir.clone(),
            include_files: false,
        };
        let Some(listing) = self.dir_cache.get(&key).cloned() else {
            self.request_dirs(key);
            return;
        };
        let Some(Dialog::List(d)) = self.dialog.as_mut() else {
            return;
        };
        if !listing.not_found && !listing.resolved_path.is_empty() {
            d.cd_resolved_dir = listing.resolved_path.clone();
        } else {
            d.cd_resolved_dir.clear();
        }
        let mut items = Vec::new();
        let cur_target = normalize_cd_target(&sp.display_prefix);
        if sp.name_prefix.is_empty() && !listing.not_found {
            items.push(Item {
                key: format!("use:{cur_target}"),
                title: "✓ Use this directory".into(),
                desc: text::tilde(&d.cd_resolved_dir),
                right: "enter".into(),
                title_color: Some(theme::SUCCESS),
                ..Default::default()
            });
        }
        let at_root = is_fs_root(&d.cd_resolved_dir);
        if !at_root
            && (sp.name_prefix.is_empty() || "..".starts_with(&sp.name_prefix.to_lowercase()))
        {
            items.push(Item {
                key: "nav:..".into(),
                title: "../".into(),
                desc: "parent directory".into(),
                right: "tab".into(),
                title_color: Some(theme::ACCENT),
                ..Default::default()
            });
        }
        for (_, label, _) in build_dir_items(&listing, &sp, false, false, false) {
            if matches!(label.as_str(), "./" | "../" | ".\\" | "..\\") {
                continue;
            }
            let short = label
                .strip_prefix(&sp.display_prefix)
                .unwrap_or(&label)
                .to_string();
            items.push(Item {
                key: format!("dir:{label}"),
                title: short,
                desc: String::new(),
                right: "tab open · enter select".into(),
                ..Default::default()
            });
        }
        if !sp.name_prefix.is_empty() && !raw.is_empty() {
            items.push(Item {
                key: format!("use:{raw}"),
                title: format!("✓ Go to {raw}"),
                desc: if listing.not_found {
                    "custom path".into()
                } else {
                    String::new()
                },
                right: "enter".into(),
                title_color: Some(theme::SUCCESS),
                ..Default::default()
            });
        }
        d.items = items;
        d.refilter();
        d.sel = 0;
    }

    /// `Tab` inside `Kind::Cd`: drills into the selected directory or goes up on `../`.
    pub fn cd_dialog_tab(&mut self) {
        let next_text = {
            let Some(Dialog::List(d)) = self.dialog.as_ref() else {
                return;
            };
            if d.kind != Kind::Cd {
                return;
            }
            let raw = d.filter.text.trim();
            if raw == "~" {
                Some("~/".to_string())
            } else if is_bare_drive(raw) {
                Some(format!("{raw}/"))
            } else if let Some(it) = d.selected() {
                if it.key == "nav:.." {
                    Some(cd_parent_nav(&d.filter.text, &d.cd_resolved_dir))
                } else {
                    it.key.strip_prefix("dir:").map(str::to_string)
                }
            } else {
                None
            }
        };
        if let Some(t) = next_text {
            if let Some(Dialog::List(d)) = self.dialog.as_mut() {
                d.cd_resolved_dir.clear();
                d.filter.set_text(&t);
            }
            self.refresh_cd_dialog();
        }
    }

    /// Confirms the raw typed path in `Kind::Cd` (`Ctrl+Enter`).
    pub fn cd_dialog_confirm_typed(&mut self) {
        let Some(Dialog::List(d)) = self.dialog.as_ref() else {
            return;
        };
        if d.kind != Kind::Cd {
            return;
        }
        let raw = d.filter.text.trim().to_string();
        let target_sid = d
            .target_sid
            .clone()
            .or_else(|| self.active_target_session());
        self.dialog = None;
        match target_sid {
            Some(sid) => {
                let path = normalize_cd_target(&raw);
                self.send_set_cwd(&sid, &path);
            }
            None => {
                let path = normalize_cd_target(&raw);
                self.send_draft_cwd(&path);
            }
        }
    }

    pub fn open_help(&mut self) {
        if self.readonly {
            self.dialog = Some(Dialog::Help(HelpDialog::observer()));
            return;
        }
        let mut cmds: Vec<(String, String)> = COMMANDS
            .iter()
            .map(|c| (c.name.to_string(), c.desc.to_string()))
            .collect();
        if let Some(cfg) = &self.config {
            cmds.extend(
                cfg.commands
                    .iter()
                    .map(|c| (c.name.clone(), c.description.clone())),
            );
        }
        self.dialog = Some(Dialog::Help(HelpDialog::new(&cmds)));
    }

    /// Enter on a list dialog.
    pub fn dialog_submit(&mut self) {
        let Some(Dialog::List(d)) = self.dialog.as_ref() else {
            return;
        };
        let kind = d.kind.clone();
        let target_sid = d.target_sid.clone();
        if kind == Kind::CloseSessions {
            self.close_from_picker();
            return;
        }
        if kind == Kind::Releases {
            self.submit_releases_dialog();
            return;
        }
        if let Some(arg) = d.asking_arg.clone() {
            let val = d.filter.text.trim().to_string();
            if arg.cmd_key == cmd::RENAME && val.is_empty() {
                self.toasts.warn("Session title cannot be empty");
                return;
            }
            self.dialog = None;
            if let Some(srv) = arg.cmd_key.strip_prefix(SERVER_COMMAND_KEY_PREFIX) {
                let sid = target_sid.or_else(|| self.active_target_session());
                self.expand_custom_command(sid, srv, &val);
            } else {
                self.run_command_for(target_sid, &arg.cmd_key, &val);
            }
            return;
        }
        if kind == Kind::Cd {
            let raw = d.filter.text.trim().to_string();
            let sel_key = d.selected().map(|i| i.key.clone());
            if sel_key.as_deref() == Some("nav:..") {
                self.cd_dialog_tab();
                return;
            }
            let chosen = match sel_key.as_deref() {
                Some(k) if k.starts_with("use:") => normalize_cd_target(&k["use:".len()..]),
                Some(k) if k.starts_with("dir:") => normalize_cd_target(&k["dir:".len()..]),
                _ if !raw.is_empty() => normalize_cd_target(&raw),
                _ => return,
            };
            self.dialog = None;
            match target_sid.or_else(|| self.active_target_session()) {
                Some(sid) => self.send_set_cwd(&sid, &chosen),
                None => self.send_draft_cwd(&chosen),
            }
            return;
        }
        let Some(item) = d.selected().cloned() else {
            return;
        };
        let key = item.key;
        if kind == Kind::Palette {
            if let Some(name) = key.strip_prefix(SERVER_COMMAND_KEY_PREFIX) {
                if let Some(Dialog::List(d)) = self.dialog.as_mut() {
                    d.begin_arg_prompt(
                        key.clone(),
                        format!("/{name}"),
                        item.title,
                        "Arguments (optional — enter to run)…".into(),
                    );
                }
                return;
            }
            if let Some(c) = find_cmd(&key)
                && matches!(c.name, cmd::RENAME | cmd::PEERNAME)
            {
                let placeholder = if c.name == cmd::RENAME {
                    "New session title…"
                } else {
                    "Peer name (leave empty to view current)…"
                };
                if let Some(Dialog::List(d)) = self.dialog.as_mut() {
                    d.begin_arg_prompt(
                        c.name.to_string(),
                        format!("/{}", c.name),
                        c.desc.to_string(),
                        placeholder.into(),
                    );
                }
                return;
            }
        }
        self.dialog = None;
        match kind {
            Kind::Palette => {
                if let Some(c) = find_cmd(&key) {
                    self.run_command_for(target_sid, c.name, "");
                }
            }
            Kind::Sessions => {
                let sid = key.split_once(':').map(|x| x.1).unwrap_or(&key).to_string();
                self.switch_to_session(&sid);
            }
            Kind::Models => {
                if let Some(m) = ModelRef::parse(&key) {
                    let sid = target_sid.or_else(|| self.active_target_session());
                    self.apply_model(sid.as_deref(), m, None);
                }
            }
            Kind::Agents => {
                let sid = target_sid.or_else(|| self.active_target_session());
                self.apply_agent(sid.as_deref(), &key, false);
            }
            Kind::Variants => {
                match target_sid.or_else(|| self.active_target_session()) {
                    Some(sid) => {
                        // Empty `key` is "default": send `Some("")` to clear variant (`None` cycles).
                        self.req(
                            Request::SetVariant {
                                session_id: sid,
                                variant: Some(key),
                            },
                            Pending::Variant,
                        );
                    }
                    None => {
                        let next = (!key.is_empty()).then_some(key);
                        self.apply_draft_variant(next);
                    }
                }
            }
            Kind::CloseSessions | Kind::Cd | Kind::Releases => {}
        }
    }

    /// ctrl+d in the sessions dialog: confirm, then close (live) / delete (history).
    pub fn dialog_delete(&mut self) {
        let Some(Dialog::List(d)) = self.dialog.as_ref() else {
            return;
        };
        if d.kind == Kind::CloseSessions {
            self.close_from_picker();
            return;
        }
        if d.kind != Kind::Sessions {
            return;
        }
        let Some(key) = d.selected().map(|i| i.key.clone()) else {
            return;
        };
        let elsewhere = key
            .strip_prefix(LIVE_KEY_PREFIX)
            .is_some_and(|s| self.attached_elsewhere(s));
        let Some(Dialog::List(d)) = self.dialog.as_mut() else {
            return;
        };
        if d.confirm.as_deref() != Some(key.as_str()) {
            d.confirm_text = if key.starts_with(LIVE_KEY_PREFIX) {
                if elsewhere {
                    "open in another frontend · ctrl+d again to close "
                } else {
                    "ctrl+d again to close "
                }
            } else {
                "ctrl+d again to delete permanently "
            }
            .into();
            d.confirm = Some(key);
            return;
        }
        d.confirm = None;
        if let Some(sid) = key.strip_prefix(LIVE_KEY_PREFIX) {
            let sid = sid.to_string();
            self.close_session(&sid);
        } else if let Some(sid) = key.strip_prefix(HISTORY_KEY_PREFIX) {
            let sid = sid.to_string();
            self.history_list.retain(|s| s.id != sid);
            if let Some(cache) = &mut self.history_filtered {
                let f_before = cache.sessions.len();
                cache.sessions.retain(|s| s.id != sid);
                if cache.sessions.len() < f_before {
                    cache.total = cache.total.saturating_sub(1);
                }
            }
            self.invalidate_resolved_sessions();
            self.req(
                Request::Delete { session_id: sid },
                Pending::Simple {
                    ok: "Session deleted".into(),
                },
            );
            if self.history_loaded {
                self.request_resolve_sessions_for_loaded_views();
            }
            self.refresh_session_dialog();
        }
    }

    /// Sends `SetPinned` to toggle `session_id`'s pin state.
    pub fn toggle_pin_session(&mut self, session_id: &str, currently_pinned: bool) {
        if self.readonly {
            return;
        }
        self.req(
            Request::SetPinned {
                session_id: session_id.to_string(),
                pinned: !currently_pinned,
            },
            Pending::SetPinned,
        );
    }

    /// ctrl+k in the sessions dialog: pin or unpin the selected session (live or history).
    pub fn dialog_toggle_pin(&mut self) {
        let Some(Dialog::List(d)) = self.dialog.as_mut() else {
            return;
        };
        if d.kind != Kind::Sessions {
            return;
        }
        d.confirm = None;
        let Some(key) = d.selected().map(|i| i.key.clone()) else {
            return;
        };
        let (sid, currently_pinned) = if let Some(sid) = key.strip_prefix(LIVE_KEY_PREFIX) {
            let pinned = self
                .live
                .iter()
                .find(|s| s.id == sid)
                .is_some_and(|s| s.pinned_at.is_some());
            (sid.to_string(), pinned)
        } else if let Some(sid) = key.strip_prefix(HISTORY_KEY_PREFIX) {
            let pinned = self
                .active_dialog_history()
                .iter()
                .chain(self.history_list.iter())
                .find(|s| s.id == sid)
                .is_some_and(|s| s.pinned_at.is_some());
            (sid.to_string(), pinned)
        } else {
            return;
        };
        self.toggle_pin_session(&sid, currently_pinned);
    }

    // -----------------------------------------------------------------------
    // Closing sessions / undo
    // -----------------------------------------------------------------------

    /// Display name of a session we know about (view, live list or history).
    pub fn session_name(&self, sid: &str) -> String {
        self.views
            .get(sid)
            .map(|v| crate::util::session_label(&v.info))
            .filter(|n| !n.is_empty())
            .or_else(|| {
                self.live
                    .iter()
                    .chain(self.history_list.iter())
                    .find(|s| s.id == sid)
                    .map(crate::util::session_label)
            })
            .unwrap_or_else(|| sid.to_string())
    }

    /// Whether `sid` is foreground in a frontend other than this one.
    pub fn attached_elsewhere(&self, sid: &str) -> bool {
        let Some(info) = self.live.iter().find(|s| s.id == sid) else {
            return false;
        };
        let ours = u32::from(
            self.current.as_deref() == Some(sid)
                && self.views.get(sid).is_some_and(|v| v.foreground),
        );
        info.attached.saturating_sub(ours) > 0
    }

    /// Unloads `sid` now (no confirmation). Closing the current session opens a new one (chat mode).
    pub fn close_session(&mut self, sid: &str) {
        if self.readonly {
            return;
        }
        if self.close_armed.take().is_some() {
            // Drop the "press again to close" hint.
            self.hint = None;
        }
        if !self.connected {
            self.toasts.warn(NOT_CONNECTED);
            return;
        }
        let name = self.session_name(sid);
        self.req(
            Request::Close {
                session_id: sid.to_string(),
            },
            Pending::Closed { name },
        );
        // Optimistic: the server's session broadcast follows, but lists update right away.
        self.live.retain(|s| s.id != sid);
        if self.current.as_deref() == Some(sid) {
            self.perm = None;
            self.question = None;
            if self.mode == Mode::Chat {
                self.leave_closed_session(sid);
            } else {
                self.views.remove(sid);
                self.watch.inputs.remove(sid);
                self.watch.shell_modes.remove(sid);
                if self.watch.drag_tile.as_deref() == Some(sid) {
                    self.watch.drag_tile = None;
                }
                if self.watch.scrub_tile.as_deref() == Some(sid) {
                    self.watch.scrub_tile = None;
                }
                self.attaching.remove(sid);
                self.current = None;
            }
        } else if self.views.get(sid).is_some_and(|v| !v.foreground) {
            self.views.remove(sid);
            self.watch.inputs.remove(sid);
            self.watch.shell_modes.remove(sid);
            if self.watch.drag_tile.as_deref() == Some(sid) {
                self.watch.drag_tile = None;
            }
            if self.watch.scrub_tile.as_deref() == Some(sid) {
                self.watch.scrub_tile = None;
            }
            self.attaching.remove(sid);
        }
        self.sync_watch();
        self.refresh_session_dialog();
    }

    /// The current session `sid` was closed: deselect to `current = None` without quitting
    /// or auto-creating a replacement session.
    fn leave_closed_session(&mut self, sid: &str) {
        self.views.remove(sid);
        self.current = None;
        self.exit_shell_mode();
        self.clear_selection();
        self.clear_scrub();
    }
    /// `/cd [PATH]` on `sid` (or draft cwd when `None`); without a path opens the directory picker.
    pub fn change_dir(&mut self, sid: Option<&str>, args: &str) {
        if self.readonly {
            return;
        }
        let path = args.trim().trim_matches(|c| c == '"' || c == '\'');
        if path.is_empty() {
            self.open_cd(sid);
            return;
        }
        match sid {
            Some(s) => self.send_set_cwd(s, path),
            None => self.send_draft_cwd(path),
        }
    }

    fn send_set_cwd(&mut self, sid: &str, path: &str) {
        let path = path.trim().trim_matches(|c| c == '"' || c == '\'');
        if path.is_empty() {
            return;
        }
        self.req(
            Request::SetCwd {
                session_id: sid.to_string(),
                path: path.to_string(),
            },
            Pending::Cwd {
                sid: sid.to_string(),
            },
        );
    }

    fn send_draft_cwd(&mut self, path: &str) {
        let path = path.trim().trim_matches(|c| c == '"' || c == '\'');
        if path.is_empty() {
            return;
        }
        if !self.connected {
            self.apply_draft_cwd(path.to_string());
            return;
        }
        self.req(
            Request::ListDirs {
                path: path.to_string(),
                cwd: Some(self.cwd.clone()),
                include_files: false,
            },
            Pending::DraftCd,
        );
    }

    fn apply_draft_cwd(&mut self, path: String) {
        self.cwd = path;
        self.toasts
            .info(format!("Working directory: {}", text::tilde(&self.cwd)));
        self.dir_cache.clear();
        let cwd = self.current_cwd();
        if self.connected {
            self.req(
                Request::GetConfig { cwd },
                Pending::Config {
                    toast_warnings: true,
                },
            );
            self.mcp_inflight = false;
            self.refresh_mcp();
        }
        self.update_autocomplete();
    }
    /// Directory of the active session/tile (falls back to the frontend's).
    fn session_cwd(&self) -> String {
        self.current_cwd().unwrap_or_else(|| self.cwd.clone())
    }

    /// Closes `sid`, asking for a second confirmation when it is open in another frontend.
    /// `again` describes how to confirm (e.g. "run the command again").
    fn close_confirmed(&mut self, sid: &str, again: &str) {
        if self.attached_elsewhere(sid) && !self.close_is_armed(sid) {
            self.arm_close(
                sid,
                &format!(
                    "\"{}\" is open in another frontend — {again} to close it",
                    self.session_name(sid)
                ),
            );
            return;
        }
        self.close_session(sid);
    }

    fn close_is_armed(&self, sid: &str) -> bool {
        self.close_armed
            .as_ref()
            .is_some_and(|(s, t)| s == sid && t.elapsed() < CONFIRM_WINDOW)
    }

    fn arm_close(&mut self, sid: &str, hint: &str) {
        self.close_armed = Some((sid.to_string(), Instant::now()));
        self.set_hint_for(hint, theme::WARNING, CONFIRM_WINDOW);
    }

    /// `ctrl+x k`: close the current session (chat) or the focused tile (split view); press twice.
    pub fn close_key(&mut self) {
        if self.readonly {
            return;
        }
        let target = match self.mode {
            Mode::Chat => self.current.clone(),
            Mode::Watch => self.watch.focus.clone(),
        };
        let Some(sid) = target else {
            self.toasts.info("No session to close");
            return;
        };
        if self.mode == Mode::Chat && self.views.get(&sid).is_some_and(|v| v.closed) {
            // Already gone on the server: just move on to a fresh session.
            self.run_command(cmd::CLOSE, "");
            return;
        }
        if self.close_is_armed(&sid) {
            self.close_session(&sid);
            return;
        }
        let name = self.session_name(&sid);
        let extra = if self.attached_elsewhere(&sid) {
            " (open in another frontend)"
        } else {
            ""
        };
        self.arm_close(
            &sid,
            &format!("press ctrl+x k again to close \"{name}\"{extra}"),
        );
    }

    /// `/close-session` without args: picker of live sessions that stays open after each close.
    fn open_close_picker(&mut self) {
        if self.readonly {
            return;
        }
        let d = ListDialog::new(Kind::CloseSessions, "Close sessions", Vec::new())
            .with_hint("enter close · tab filter · stays open to close more · esc done");
        self.dialog = Some(Dialog::List(d));
        self.refresh_session_dialog();
        self.req(Request::ListSessions, Pending::LiveList);
    }

    /// Enter / ctrl+d in the close picker.
    fn close_from_picker(&mut self) {
        let Some(Dialog::List(d)) = self.dialog.as_mut() else {
            return;
        };
        let Some(key) = d.selected().map(|i| i.key.clone()) else {
            return;
        };
        let Some(sid) = key.strip_prefix(LIVE_KEY_PREFIX).map(str::to_string) else {
            return;
        };
        let elsewhere = self.attached_elsewhere(&sid);
        let Some(Dialog::List(d)) = self.dialog.as_mut() else {
            return;
        };
        if elsewhere && d.confirm.as_deref() != Some(key.as_str()) {
            d.confirm = Some(key);
            d.confirm_text = "open in another frontend · enter again to close ".into();
            return;
        }
        d.confirm = None;
        self.close_session(&sid);
    }

    pub fn undo_message(&mut self, sid: &str, msg: &str) {
        if self.readonly {
            return;
        }
        let Some(v) = self.views.get(sid) else { return };
        let Some(i) = v.find(msg) else { return };
        let count = v.total_messages.saturating_sub(v.loaded_start + i as u64) as usize;
        let busy = v.is_busy();
        let armed = self
            .undo_armed
            .as_ref()
            .is_some_and(|(m, t)| m == msg && t.elapsed() < CONFIRM_WINDOW);
        if busy && !armed {
            self.undo_armed = Some((msg.to_string(), Instant::now()));
            self.set_hint_for(
                "click ↶ undo again to undo (aborts the running turn)",
                theme::WARNING,
                CONFIRM_WINDOW,
            );
            return;
        }
        self.undo_armed = None;
        self.hint = None;
        self.clear_selection();
        let p = Pending::Undo {
            sid: sid.to_string(),
            count: Some(count),
        };
        self.req(
            Request::Undo {
                session_id: sid.to_string(),
                message_id: Some(msg.to_string()),
            },
            p,
        );
    }

    // -----------------------------------------------------------------------
    // Terminal title / exit screen
    // -----------------------------------------------------------------------

    /// Terminal window title: `R|<session title>` (name when untitled), `R|watch (N)` in split view.
    pub fn terminal_title(&self) -> String {
        if self.readonly {
            if let Some(sid) = &self.watch.zoom {
                let label = self.session_name(sid);
                return format!("R|observer: {}", text::truncate(&label, TITLE_MAX_CHARS));
            }
            return format!("R|observer ({})", self.tile_ids().len());
        }
        if self.mode == Mode::Watch {
            return format!("R|watch ({})", self.tile_ids().len());
        }
        let label = self
            .cur()
            .map(|v| crate::util::session_label(&v.info))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "ref".into());
        format!("R|{}", text::truncate(&label, TITLE_MAX_CHARS))
    }

    /// Text printed to stdout after the TUI exits (logo + resume hint), if any.
    pub fn epilogue(&self) -> Option<String> {
        if self.readonly {
            return None;
        }
        let v = self.cur()?;
        let resumable = !v.is_empty();
        Some(epilogue_text(&v.info, resumable))
    }

    pub fn model_display(&self, m: &ModelRef) -> String {
        find_model(self.models(), m)
            .map(|x| x.name.clone())
            .unwrap_or_else(|| m.model.clone())
    }

    pub fn provider_display(&self, m: &ModelRef) -> String {
        self.config
            .as_ref()
            .and_then(|c| c.models.iter().find(|x| x.provider == m.provider))
            .map(|x| {
                if x.provider_name.is_empty() {
                    x.provider.clone()
                } else {
                    x.provider_name.clone()
                }
            })
            .unwrap_or_else(|| m.provider.clone())
    }

    // -----------------------------------------------------------------------
    // Commands
    // -----------------------------------------------------------------------
    pub fn run_command(&mut self, name: &str, args: &str) {
        let target = self.active_target_session();
        self.run_command_for(target, name, args);
    }

    pub fn run_command_for(&mut self, target_sid: Option<String>, name: &str, args: &str) {
        let args = args.trim();
        let canonical = find_cmd(name).map_or(name, |c| c.name);
        if self.readonly
            && !matches!(
                canonical,
                cmd::THINKING | cmd::DETAILS | cmd::COPY | cmd::HELP | cmd::EXIT
            )
        {
            return;
        }
        // Commands needing backend data run once it has arrived (startup race).
        let needs_config = matches!(canonical, cmd::MODELS | cmd::AGENTS | cmd::VARIANT);
        let needs_session = matches!(
            canonical,
            cmd::COMPACT
                | cmd::UNDO
                | cmd::RENAME
                | cmd::EXPORT
                | cmd::COPY
                | cmd::RETRY
                | cmd::PEERS
                | cmd::PEERNAME
                | cmd::PEERS_INBOX
                | cmd::PEERS_OUTBOX
        );
        let session_ready = match target_sid.as_deref().and_then(|id| self.views.get(id)) {
            Some(v) if canonical == cmd::COPY => v.loaded,
            Some(_) => true,
            None => false,
        };
        if (needs_config && self.config.is_none()) || (needs_session && !session_ready) {
            if self.connected || !self.ever_connected {
                self.deferred = Some((
                    target_sid,
                    canonical.to_string(),
                    args.to_string(),
                    Instant::now(),
                ));
                return;
            }
            self.toasts.warn(NOT_CONNECTED);
            return;
        }
        match canonical {
            cmd::NEW => {
                self.create_session(None);
            }
            cmd::SESSIONS => {
                if args.is_empty() {
                    self.open_sessions();
                } else {
                    self.switch_session_by_query(args, false);
                }
            }
            cmd::MODELS => {
                if args.is_empty() {
                    self.open_models_for(target_sid, None);
                } else {
                    self.switch_model_by_query(target_sid, args);
                }
            }
            cmd::AGENTS => {
                if args.is_empty() {
                    self.open_agents_for(target_sid, None);
                } else {
                    self.switch_agent_by_query(target_sid, args);
                }
            }
            cmd::VARIANT => {
                if args.is_empty() {
                    self.open_variants_for(target_sid);
                } else {
                    self.set_variant_by_query(target_sid.as_deref(), args);
                }
            }
            cmd::COMPACT => {
                if let Some(sid) = target_sid {
                    self.req(
                        Request::Compact { session_id: sid },
                        Pending::Simple { ok: String::new() },
                    );
                }
            }
            cmd::UNDO => {
                if let Some(sid) = target_sid {
                    let p = Pending::Undo {
                        sid: sid.clone(),
                        count: None,
                    };
                    self.req(
                        Request::Undo {
                            session_id: sid,
                            message_id: None,
                        },
                        p,
                    );
                }
            }
            cmd::RENAME => {
                if args.is_empty() {
                    if self.mode == Mode::Watch
                        && let Some(sid) = target_sid
                    {
                        self.watch
                            .inputs
                            .entry(sid)
                            .or_default()
                            .set_text(&format!("/{} ", cmd::RENAME));
                    } else {
                        self.editor.set_text(&format!("/{} ", cmd::RENAME));
                    }
                } else if let Some(sid) = target_sid {
                    self.req(
                        Request::SetTitle {
                            session_id: sid,
                            title: args.to_string(),
                        },
                        Pending::Simple {
                            ok: format!("Renamed to \"{args}\""),
                        },
                    );
                }
            }
            cmd::PIN => {
                if args.is_empty() {
                    match target_sid {
                        Some(sid) => {
                            let pinned = self
                                .views
                                .get(&sid)
                                .map(|v| v.info.pinned_at.is_some())
                                .or_else(|| {
                                    self.live
                                        .iter()
                                        .chain(self.history_list.iter())
                                        .find(|s| s.id == sid)
                                        .map(|s| s.pinned_at.is_some())
                                })
                                .unwrap_or(false);
                            self.toggle_pin_session(&sid, pinned);
                        }
                        None => self.toasts.info("No active session to pin"),
                    }
                } else {
                    self.pin_session_by_query(args, false);
                }
            }
            cmd::GOAL => self.run_goal_command(target_sid.as_deref(), args),
            cmd::PEERS | cmd::PEERNAME | cmd::PEERS_INBOX | cmd::PEERS_OUTBOX => {
                if let Some(sid) = target_sid {
                    let (command, title) = match canonical {
                        cmd::PEERS => (cmd::PEERS, "Peers"),
                        cmd::PEERNAME => (cmd::PEERS_NAME, "Peer name"),
                        cmd::PEERS_INBOX => (cmd::PEERS_INBOX, "Peer inbox"),
                        _ => (cmd::PEERS_OUTBOX, "Peer outbox"),
                    };
                    self.req(
                        Request::PeerCommand {
                            session_id: sid,
                            command: command.to_string(),
                            args: args.to_string(),
                        },
                        Pending::Text {
                            title: title.to_string(),
                        },
                    );
                }
            }
            cmd::CLOSE => match target_sid {
                Some(sid) if self.views.get(&sid).is_some_and(|v| !v.closed) => {
                    self.close_session(&sid)
                }
                Some(sid) => self.leave_closed_session(&sid),
                None => self.toasts.info("No session to close"),
            },
            cmd::DETACH => self.detach_current(),
            cmd::RETRY => {
                if let Some(sid) = target_sid {
                    self.retry_now(&sid);
                }
            }
            cmd::STASH => {
                let name = (!args.is_empty()).then(|| args.to_string());
                self.stash_all(name);
            }
            cmd::STASHED => self.open_stash(),
            cmd::BACKEND => self.open_backend_with_args(args),
            cmd::CD => {
                self.change_dir(target_sid.as_deref(), args);
            }
            cmd::CLOSE_SESSION => self.close_by_name(args),
            cmd::EXPORT => {
                if let Some(sid) = target_sid {
                    let base = self.cwd_of(Some(&sid));
                    let p = if args.is_empty() {
                        format!("ref-session-{sid}.md")
                    } else {
                        args.trim_matches(|c| c == '"' || c == '\'').to_string()
                    };
                    let p = if is_tilde_or_rooted_path(&p) {
                        p
                    } else {
                        std::path::Path::new(&base)
                            .join(&p)
                            .to_string_lossy()
                            .into_owned()
                    };
                    self.req(
                        Request::Export {
                            session_id: sid,
                            path: p,
                        },
                        Pending::Export,
                    );
                }
            }
            cmd::COPY => {
                let raw = target_sid
                    .as_deref()
                    .and_then(|id| self.views.get(id))
                    .and_then(|v| {
                        v.materialized_iter()
                            .rev()
                            .find(|m| {
                                m.role == ref_proto::Role::Assistant && !m.raw_text().is_empty()
                            })
                            .map(|m| m.raw_text())
                    });
                match raw {
                    Some(r) => self.copy_text(&r, "last assistant message"),
                    None => self.toasts.warn("No assistant message yet"),
                }
            }
            cmd::THINKING => self.toggle_thinking(),
            cmd::DETAILS => self.toggle_details(),
            cmd::WATCH => self.toggle_watch(),
            cmd::SIDEBAR => {
                self.sidebar = !self.sidebar;
                if self.sidebar {
                    self.refresh_mcp();
                }
            }
            cmd::JUMP => self.run_jump_command(target_sid.as_deref(), args),
            cmd::WINDOW => self.set_message_window(args),
            cmd::RELOAD => {
                let cwd = self.current_cwd();
                self.req(Request::ReloadConfig { cwd }, Pending::ReloadConfig);
            }
            cmd::UPDATE => self.run_update_command(args),
            cmd::RESTORE => self.run_restore_command(args),
            cmd::EDITOR => self.run_editor = true,
            cmd::HELP => self.open_help(),
            cmd::MCP => {
                let select = (!args.is_empty()).then_some(args);
                self.open_mcp(select);
            }
            cmd::EXIT => self.quit = true,
            _ => {}
        }
    }

    fn sync_live_and_history_info(&mut self, info: &SessionInfo) {
        if let Some(s) = self.live.iter_mut().find(|s| s.id == info.id) {
            *s = info.clone();
        }
        let sync_history = |s: &mut SessionInfo| {
            s.title = info.title.clone();
            s.name = info.name.clone();
            s.cwd = info.cwd.clone();
            s.goal = info.goal.clone();
        };
        if let Some(s) = self.history_list.iter_mut().find(|s| s.id == info.id) {
            sync_history(s);
        }
        if let Some(cache) = &mut self.history_filtered
            && let Some(s) = cache.sessions.iter_mut().find(|s| s.id == info.id)
        {
            sync_history(s);
        }
    }

    fn current_goal_for(&self, sid: Option<&str>) -> Option<SessionGoal> {
        match sid {
            Some(id) => self.views.get(id).and_then(|v| v.info.goal.clone()),
            None => self.draft.goal.clone(),
        }
    }

    fn apply_goal_update(&mut self, sid: Option<&str>, goal: Option<SessionGoal>) {
        let normalized = goal.and_then(|mut g| {
            g.text = g.text.trim().to_string();
            (!g.is_empty()).then_some(g)
        });
        if let Some(id) = sid {
            self.req(
                Request::SetGoal {
                    session_id: id.to_string(),
                    goal: normalized,
                },
                Pending::SetGoal,
            );
        } else {
            let summary = format_goal_summary(normalized.as_ref());
            self.draft.goal = normalized;
            self.toasts.info(summary);
        }
    }

    fn run_goal_command(&mut self, sid: Option<&str>, args: &str) {
        const USAGE: &str = "Usage: /goal [text <text>|add <path>...|files <path>...|remove <path>...|clear [text|files]]";
        let trimmed = args.trim();
        if trimmed.is_empty() {
            let goal = self.current_goal_for(sid);
            self.toasts.info(format_goal_display(goal.as_ref()));
            return;
        }
        if self.readonly {
            return;
        }
        let (sub, rest) = match trimmed.find(char::is_whitespace) {
            Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
            None => (trimmed, ""),
        };
        let mut next = self.current_goal_for(sid).unwrap_or_default();
        match sub.to_ascii_lowercase().as_str() {
            "text" => {
                if rest.is_empty() {
                    self.toasts
                        .warn("Usage: /goal text <text> (or /goal clear text)");
                    return;
                }
                next.text = rest.to_string();
                self.apply_goal_update(sid, Some(next));
            }
            "add" => {
                let paths = text::split_shell_words(rest);
                if paths.is_empty() {
                    self.toasts.warn("Usage: /goal add <path> [path2 ...]");
                    return;
                }
                for p in paths {
                    if !next.files.iter().any(|existing| existing == &p) {
                        next.files.push(p);
                    }
                }
                self.apply_goal_update(sid, Some(next));
            }
            "files" => {
                let paths = text::split_shell_words(rest);
                if paths.is_empty() {
                    self.toasts
                        .warn("Usage: /goal files <path> [...] (or /goal clear files)");
                    return;
                }
                let mut files = Vec::new();
                for p in paths {
                    if !files.iter().any(|existing| existing == &p) {
                        files.push(p);
                    }
                }
                next.files = files;
                self.apply_goal_update(sid, Some(next));
            }
            "remove" | "rm" => {
                let queries = text::split_shell_words(rest);
                if queries.is_empty() {
                    self.toasts.warn("Usage: /goal remove <path> [...]");
                    return;
                }
                let base = self.cwd_of(sid);
                let mut to_remove = Vec::new();
                for q in queries {
                    match find_goal_file_index(&next.files, &base, &q) {
                        Ok(idx) => {
                            if !to_remove.contains(&idx) {
                                to_remove.push(idx);
                            }
                        }
                        Err(msg) => {
                            self.toasts.error(msg);
                            return;
                        }
                    }
                }
                to_remove.sort_unstable_by(|a, b| b.cmp(a));
                for idx in to_remove {
                    next.files.remove(idx);
                }
                self.apply_goal_update(sid, (!next.is_empty()).then_some(next));
            }
            "clear" => match rest.to_ascii_lowercase().as_str() {
                "" => self.apply_goal_update(sid, None),
                "text" => {
                    next.text.clear();
                    self.apply_goal_update(sid, (!next.is_empty()).then_some(next));
                }
                "files" => {
                    next.files.clear();
                    self.apply_goal_update(sid, (!next.is_empty()).then_some(next));
                }
                _ => self.toasts.warn("Usage: /goal clear [text|files]"),
            },
            _ => self.toasts.warn(USAGE),
        }
    }

    pub fn retry_now(&mut self, sid: &str) {
        if self.readonly {
            return;
        }
        self.req(
            Request::RetryNow {
                session_id: sid.to_string(),
            },
            Pending::RetryNow,
        );
    }

    pub fn update_footer_hint(&self) -> Option<String> {
        let st = self.update_status.as_ref()?;
        match st.phase {
            UpdatePhase::Downloading => {
                if let Some(total) = st.total_bytes
                    && total > 0
                {
                    let pct = st.downloaded_bytes.saturating_mul(100) / total;
                    return Some(format!("↓ {}%", pct.min(100)));
                }
                Some("↓ updating".into())
            }
            UpdatePhase::Verifying | UpdatePhase::Extracting | UpdatePhase::Applying => {
                Some("↓ updating".into())
            }
            UpdatePhase::Idle | UpdatePhase::Checking | UpdatePhase::Error => {
                if st.has_update {
                    let ver = st
                        .latest_tag
                        .as_deref()
                        .or(st.latest_version.as_deref())
                        .unwrap_or("update");
                    Some(format!("↑ {ver}"))
                } else {
                    None
                }
            }
        }
    }

    fn run_update_command(&mut self, args: &str) {
        if self.readonly {
            return;
        }
        let trimmed = args.trim();
        let (sub, rest) = match trimmed.split_once(char::is_whitespace) {
            Some((a, b)) => (a, b.trim()),
            None => (trimmed, ""),
        };
        match sub.to_ascii_lowercase().as_str() {
            "" | "check" => {
                self.toasts.info("Checking for updates…");
                self.invalidate_releases_cache();
                self.req(
                    Request::CheckUpdate {
                        force: Some(true),
                        include_prerelease: None,
                    },
                    Pending::UpdateStatus { verbose: true },
                );
            }
            "notes" => {
                if rest.is_empty() {
                    self.open_releases_dialog();
                } else {
                    let tag = rest.to_string();
                    self.release_notes_gen = self.release_notes_gen.wrapping_add(1);
                    let generation = self.release_notes_gen;
                    self.req(
                        Request::GetReleaseNotes { tag: tag.clone() },
                        Pending::ReleaseNotes {
                            tag,
                            return_to_releases: false,
                            generation,
                        },
                    );
                }
            }
            "apply" => {
                let tag = (!rest.is_empty()).then(|| rest.to_string());
                let include_prerelease =
                    tag.as_deref().and_then(|t| t.contains('-').then_some(true));
                self.req(
                    Request::ApplyUpdate {
                        tag,
                        include_prerelease,
                    },
                    Pending::ApplyUpdate,
                );
            }
            _ => {
                self.toasts
                    .warn("Usage: /update [check | notes [tag] | apply [tag]]");
            }
        }
    }

    fn on_update_status_event(&mut self, status: UpdateStatusInfo) {
        let prev_phase = self.update_status.as_ref().map(|s| s.phase);
        if status.phase == UpdatePhase::Error
            && prev_phase != Some(UpdatePhase::Error)
            && let Some(err) = &status.error
        {
            self.toasts.error(format!("Update failed: {err}"));
        }
        self.update_status = Some(status);
    }

    fn on_update_applying(&mut self, from_version: String, to_version: String, relaunch: bool) {
        self.pending_update_relaunch = Some((from_version, to_version, relaunch));
        self.quit = true;
    }

    fn on_update_status_response(&mut self, result: &Value, verbose: bool) {
        let status = match parse_field::<UpdateStatusInfo>(result, "status") {
            Ok(s) => s,
            Err(e) => {
                if verbose {
                    self.toasts
                        .error(format!("Malformed update status response: {e}"));
                }
                return;
            }
        };
        if !verbose {
            if let Some(from) = &status.just_updated_from {
                self.toasts
                    .info(format!("Updated ref {from} → {}", status.current_version));
                self.req(Request::AckUpdated, Pending::AckUpdated);
            } else if status.phase == UpdatePhase::Error
                && let Some(err) = &status.error
            {
                self.toasts.error(format!("Update failed: {err}"));
            }
            self.update_status = Some(status);
            return;
        }
        if status.phase == UpdatePhase::Error
            && let Some(err) = &status.error
        {
            self.toasts.error(format!("Update check failed: {err}"));
        } else if status.has_update {
            let latest = status
                .latest_tag
                .as_deref()
                .or(status.latest_version.as_deref())
                .unwrap_or("newer version");
            if status.can_apply_update {
                self.toasts.info(format!(
                    "Update available: {} → {latest}. Run /update apply or /update notes",
                    status.current_version
                ));
            } else {
                let reason = status
                    .cannot_apply_reason
                    .as_deref()
                    .unwrap_or("auto-update unavailable");
                if let Some(url) = &status.latest_url {
                    self.toasts.info(format!(
                        "Update available: {} → {latest} ({reason}) — {url}",
                        status.current_version
                    ));
                } else {
                    self.toasts.info(format!(
                        "Update available: {} → {latest} ({reason})",
                        status.current_version
                    ));
                }
            }
        } else {
            self.toasts
                .info(format!("ref {} is up to date", status.current_version));
        }
        let is_error = status.phase == UpdatePhase::Error;
        self.update_status = Some(status);
        use serde::Deserialize as _;
        if let Some(raw_catalog) = result.get("catalog")
            && let Ok(page) = ReleaseListPage::deserialize(raw_catalog)
        {
            self.releases_cache = page.releases;
            self.releases_cache_loaded = true;
            self.releases_cache_inflight = false;
            self.releases_cache_failed = false;
            self.releases_cache_include_prerelease = Some(page.include_prerelease);
            self.releases_cache_gen = self.releases_cache_gen.wrapping_add(1);
            self.update_autocomplete();
            self.ensure_releases_cached();
        } else if !is_error {
            self.ensure_releases_cached();
        }
    }

    fn current_version(&self) -> &str {
        self.update_status
            .as_ref()
            .map(|s| s.current_version.as_str())
            .filter(|v| !v.is_empty())
            .unwrap_or(ref_proto::APP_VERSION)
    }

    fn default_releases_include_prerelease(&self) -> bool {
        is_prerelease_version(self.current_version())
            || self
                .update_status
                .as_ref()
                .is_some_and(|s| s.has_update && s.latest_prerelease)
    }

    fn invalidate_releases_cache(&mut self) {
        self.releases_cache.clear();
        self.releases_cache_loaded = false;
        self.releases_cache_inflight = false;
        self.releases_cache_failed = false;
        self.releases_cache_include_prerelease = None;
        self.releases_cache_gen = self.releases_cache_gen.wrapping_add(1);
    }

    pub fn open_releases_dialog(&mut self) {
        if self.readonly {
            return;
        }
        self.releases_cache_failed = false;
        let include_prerelease = self.default_releases_include_prerelease();
        self.releases_browser_gen = self.releases_browser_gen.wrapping_add(1);
        self.release_notes_gen = self.release_notes_gen.wrapping_add(1);
        let generation = self.releases_browser_gen;
        if self.releases_cache_loaded
            && self.releases_cache_include_prerelease == Some(include_prerelease)
        {
            let releases = self.releases_cache.clone();
            let select_tag = releases
                .iter()
                .find(|r| r.is_current)
                .or_else(|| releases.first())
                .map(|r| r.tag.clone());
            self.releases_browser = Some(ReleasesBrowserState {
                releases,
                include_prerelease,
                loading: false,
                generation,
                saved_filter: String::new(),
                saved_selected_tag: None,
            });
            let items = self.build_releases_dialog_items();
            let mut d =
                ListDialog::new(Kind::Releases, "Release Notes", items).with_hint(RELEASES_HINT);
            d.include_prerelease = include_prerelease;
            d.empty_message = "No releases found".into();
            if let Some(tag) = select_tag {
                d.select_key(&tag);
            }
            self.dialog = Some(Dialog::List(d));
            return;
        }
        self.releases_browser = Some(ReleasesBrowserState {
            releases: Vec::new(),
            include_prerelease,
            loading: true,
            generation,
            saved_filter: String::new(),
            saved_selected_tag: None,
        });
        let items = self.build_releases_dialog_items();
        let mut d =
            ListDialog::new(Kind::Releases, "Release Notes", items).with_hint(RELEASES_HINT);
        d.include_prerelease = include_prerelease;
        d.empty_message = "No releases found".into();
        self.dialog = Some(Dialog::List(d));
        self.req(
            Request::ListReleases {
                page: None,
                per_page: None,
                include_prerelease: Some(include_prerelease),
                summary_only: Some(true),
            },
            Pending::ReleasesCatalog { generation },
        );
    }

    pub fn reopen_releases_dialog(&mut self) {
        if self.readonly {
            return;
        }
        let Some((include_prerelease, saved_filter, saved_selected_tag)) =
            self.releases_browser.as_ref().map(|s| {
                (
                    s.include_prerelease,
                    s.saved_filter.clone(),
                    s.saved_selected_tag.clone(),
                )
            })
        else {
            self.dialog = None;
            return;
        };
        let items = self.build_releases_dialog_items();
        let mut d =
            ListDialog::new(Kind::Releases, "Release Notes", items).with_hint(RELEASES_HINT);
        d.include_prerelease = include_prerelease;
        d.empty_message = "No releases found".into();
        if !saved_filter.is_empty() {
            d.filter.set_text(&saved_filter);
            d.refilter();
        }
        if let Some(tag) = saved_selected_tag {
            d.select_key(&tag);
        }
        self.dialog = Some(Dialog::List(d));
    }

    pub fn toggle_releases_prerelease(&mut self) {
        if !matches!(&self.dialog, Some(Dialog::List(d)) if d.kind == Kind::Releases) {
            return;
        }
        let next_pre = self.releases_browser.as_ref().map_or_else(
            || !self.default_releases_include_prerelease(),
            |s| !s.include_prerelease,
        );
        self.invalidate_releases_cache();
        self.releases_browser_gen = self.releases_browser_gen.wrapping_add(1);
        self.release_notes_gen = self.release_notes_gen.wrapping_add(1);
        let generation = self.releases_browser_gen;
        self.releases_browser = Some(ReleasesBrowserState {
            releases: Vec::new(),
            include_prerelease: next_pre,
            loading: true,
            generation,
            saved_filter: String::new(),
            saved_selected_tag: None,
        });
        if let Some(Dialog::List(d)) = self.dialog.as_mut() {
            d.include_prerelease = next_pre;
        }
        self.sync_releases_dialog(None);
        self.req(
            Request::ListReleases {
                page: None,
                per_page: None,
                include_prerelease: Some(next_pre),
                summary_only: Some(true),
            },
            Pending::ReleasesCatalog { generation },
        );
    }

    fn submit_releases_dialog(&mut self) {
        let (key, filter_text) = {
            let Some(Dialog::List(d)) = self.dialog.as_ref() else {
                return;
            };
            if d.kind != Kind::Releases {
                return;
            }
            let Some(item) = d.selected() else {
                return;
            };
            (item.key.clone(), d.filter.text.clone())
        };
        if key == RELEASES_LOADING_KEY {
            return;
        }
        if let Some(state) = self.releases_browser.as_mut() {
            state.saved_filter = filter_text;
            state.saved_selected_tag = Some(key.clone());
        } else {
            return;
        }
        self.release_notes_gen = self.release_notes_gen.wrapping_add(1);
        let generation = self.release_notes_gen;
        self.req(
            Request::GetReleaseNotes { tag: key.clone() },
            Pending::ReleaseNotes {
                tag: key,
                return_to_releases: true,
                generation,
            },
        );
    }

    fn on_releases_catalog_response(&mut self, generation: u64, result: Value) {
        let page: ReleaseListPage = match serde_json::from_value(result) {
            Ok(p) => p,
            Err(e) => {
                self.on_releases_catalog_error(
                    generation,
                    Some(format!("Malformed release list response: {e}")),
                );
                return;
            }
        };
        let select_tag = {
            let Some(state) = self.releases_browser.as_mut() else {
                return;
            };
            if state.generation != generation {
                return;
            }
            state.loading = false;
            state.include_prerelease = page.include_prerelease;
            state.releases = page.releases.clone();
            state
                .releases
                .iter()
                .find(|r| r.is_current)
                .or_else(|| state.releases.first())
                .map(|r| r.tag.clone())
        };
        self.releases_cache = page.releases;
        self.releases_cache_loaded = true;
        self.releases_cache_inflight = false;
        self.releases_cache_failed = false;
        self.releases_cache_include_prerelease = Some(page.include_prerelease);
        self.releases_cache_gen = self.releases_cache_gen.wrapping_add(1);
        self.update_autocomplete();
        if let Some(Dialog::List(d)) = self.dialog.as_mut()
            && d.kind == Kind::Releases
            && let Some(state) = &self.releases_browser
        {
            d.include_prerelease = state.include_prerelease;
        }
        self.sync_releases_dialog(select_tag.as_deref());
    }

    fn on_releases_catalog_error(&mut self, generation: u64, toast: Option<String>) {
        let matched = if let Some(state) = self.releases_browser.as_mut()
            && state.generation == generation
        {
            state.loading = false;
            true
        } else {
            false
        };
        if matched {
            self.sync_releases_dialog(None);
        }
        if let Some(msg) = toast {
            self.toasts.error(msg);
        }
    }

    fn sync_releases_dialog(&mut self, select_key: Option<&str>) {
        if !matches!(&self.dialog, Some(Dialog::List(d)) if d.kind == Kind::Releases) {
            return;
        }
        let items = self.build_releases_dialog_items();
        if let Some(Dialog::List(d)) = self.dialog.as_mut()
            && d.kind == Kind::Releases
        {
            d.set_items(items);
            if let Some(key) = select_key {
                d.select_key(key);
            }
        }
    }

    fn is_latest_release(
        &self,
        rel: &ReleaseSummary,
        index: usize,
        include_prerelease: bool,
    ) -> bool {
        if include_prerelease {
            return index == 0;
        }
        if let Some(latest_tag) = self
            .update_status
            .as_ref()
            .filter(|s| !s.latest_prerelease)
            .and_then(|s| s.latest_tag.as_deref())
        {
            return rel.tag == latest_tag;
        }
        index == 0 && !rel.prerelease
    }

    fn build_releases_dialog_items(&self) -> Vec<Item> {
        let Some(state) = &self.releases_browser else {
            return Vec::new();
        };
        if state.loading && state.releases.is_empty() {
            return vec![Item {
                key: RELEASES_LOADING_KEY.into(),
                title: "Loading releases…".into(),
                spinner: true,
                title_color: Some(theme::MUTED),
                ..Item::default()
            }];
        }
        let now_ms = ref_proto::now_ms();
        state
            .releases
            .iter()
            .enumerate()
            .map(|(idx, rel)| {
                let is_latest = self.is_latest_release(rel, idx, state.include_prerelease);
                let mut desc_parts = Vec::new();
                if rel.is_current {
                    desc_parts.push("current".to_string());
                }
                if is_latest {
                    desc_parts.push("latest".to_string());
                }
                let name_line = text::one_line(&rel.name);
                if !name_line.is_empty() && !same_tag_and_name(&rel.tag, &name_line) {
                    desc_parts.push(name_line);
                }
                let (badge_label, badge_color) = if rel.prerelease {
                    ("pre-release", theme::WARNING)
                } else {
                    ("stable", theme::SUCCESS)
                };
                let right = format_release_relative_at(&rel.published_at, now_ms);
                let marker_glyph = if rel.is_current { SELECTED_GLYPH } else { " " };
                let keywords = format!(
                    "{} {} {} {} {} {}",
                    rel.tag,
                    rel.name,
                    if rel.prerelease {
                        "pre-release prerelease"
                    } else {
                        "stable"
                    },
                    if rel.is_current { "current" } else { "" },
                    if is_latest { "latest" } else { "" },
                    rel.published_at,
                );
                Item {
                    key: rel.tag.clone(),
                    title: rel.tag.clone(),
                    desc: desc_parts.join(" · "),
                    right,
                    badge: Some((badge_label.into(), badge_color)),
                    marker: Some((marker_glyph.into(), theme::SUCCESS)),
                    keywords,
                    ..Item::default()
                }
            })
            .collect()
    }

    fn build_release_notes_dialog(
        &self,
        rel: &ReleaseSummary,
        return_to_releases: bool,
    ) -> HelpDialog {
        let md = format_release_notes_markdown(rel);
        let width = self.screen.width.saturating_sub(6).clamp(40, 100);
        let hint = if return_to_releases {
            RELEASE_NOTES_BACK_HINT
        } else {
            RELEASE_NOTES_CLOSE_HINT
        };
        HelpDialog::markdown(&format!("Release Notes — {}", rel.tag), &md, width)
            .with_hint(hint)
            .with_return_to_releases(return_to_releases)
    }

    fn ensure_releases_cached(&mut self) {
        let want_pre = self.default_releases_include_prerelease();
        let fresh =
            self.releases_cache_loaded && self.releases_cache_include_prerelease == Some(want_pre);
        if fresh || self.releases_cache_inflight || self.releases_cache_failed || !self.connected {
            return;
        }
        self.releases_cache_inflight = true;
        let generation = self.releases_cache_gen;
        self.req(
            Request::ListReleases {
                page: None,
                per_page: None,
                include_prerelease: Some(want_pre),
                summary_only: Some(true),
            },
            Pending::ReleasesCache {
                include_prerelease: want_pre,
                generation,
            },
        );
    }

    fn on_releases_cache_response(
        &mut self,
        include_prerelease: bool,
        generation: u64,
        result: Value,
    ) {
        if generation != self.releases_cache_gen {
            return;
        }
        self.releases_cache_inflight = false;
        let Ok(page) = serde_json::from_value::<ReleaseListPage>(result) else {
            self.releases_cache_failed = true;
            return;
        };
        self.releases_cache = page.releases;
        self.releases_cache_loaded = true;
        self.releases_cache_failed = false;
        self.releases_cache_include_prerelease = Some(include_prerelease);
        self.update_autocomplete();
    }

    fn on_release_notes_response(
        &mut self,
        _tag: String,
        return_to_releases: bool,
        generation: u64,
        result: Value,
    ) {
        if generation != self.release_notes_gen {
            return;
        }
        if return_to_releases
            && !matches!(&self.dialog, Some(Dialog::List(d)) if d.kind == Kind::Releases)
        {
            return;
        }
        let rel: ReleaseSummary = match serde_json::from_value(result) {
            Ok(r) => r,
            Err(e) => {
                self.toasts
                    .error(format!("Malformed release notes response: {e}"));
                return;
            }
        };
        self.dialog = Some(Dialog::Help(
            self.build_release_notes_dialog(&rel, return_to_releases),
        ));
    }

    fn on_apply_update_response(&mut self, result: &Value) {
        match parse_field::<UpdateStatusInfo>(result, "status") {
            Ok(status) => {
                self.update_status = Some(status);
                self.toasts.info("Downloading update…");
            }
            Err(e) => {
                self.toasts
                    .error(format!("Malformed apply_update response: {e}"));
            }
        }
    }

    pub fn run_tool_now(&mut self, sid: &str, call_id: Option<String>) {
        if self.readonly {
            return;
        }
        self.req(
            Request::RunToolNow {
                session_id: sid.to_string(),
                call_id,
            },
            Pending::RunToolNow,
        );
    }

    pub fn stash_all(&mut self, name: Option<String>) {
        if self.readonly {
            return;
        }
        self.req(Request::StashAll { name }, Pending::StashAll);
    }

    pub fn open_stash(&mut self) {
        if self.readonly {
            return;
        }
        let mut d = StashDialog::new();
        d.sync(&self.groups);
        self.dialog = Some(Dialog::Stash(d));
        if self.connected {
            self.req(Request::ListGroups, Pending::Groups { ok: None });
        }
    }

    pub fn sync_stash_dialog(&mut self) {
        if let Some(Dialog::Stash(d)) = self.dialog.as_mut() {
            d.sync(&self.groups);
        }
    }

    pub fn handle_stash_command(&mut self, command: StashCommand) {
        if self.readonly {
            return;
        }
        match command {
            StashCommand::Close => self.dialog = None,
            StashCommand::Refresh => {
                self.req(Request::ListGroups, Pending::Groups { ok: None });
            }
            StashCommand::StashAll { name } => self.stash_all(name),
            StashCommand::CreateGroup { name } => {
                self.req(
                    Request::CreateGroup {
                        name,
                        session_ids: Vec::new(),
                        stash_live: false,
                    },
                    Pending::CreateGroup,
                );
            }
            StashCommand::RenameGroup { group_id, name } => {
                self.req(
                    Request::RenameGroup { group_id, name },
                    Pending::Groups {
                        ok: Some("Renamed group".into()),
                    },
                );
            }
            StashCommand::SetLocked { group_id, locked } => {
                self.req(
                    Request::SetGroupLocked { group_id, locked },
                    Pending::Groups {
                        ok: Some(if locked {
                            "Locked group".into()
                        } else {
                            "Unlocked group".into()
                        }),
                    },
                );
            }
            StashCommand::DeleteGroup { group_id } => {
                self.req(
                    Request::DeleteGroup { group_id },
                    Pending::Groups {
                        ok: Some("Deleted group".into()),
                    },
                );
            }
            StashCommand::RestoreGroup { group_id } => {
                self.req(Request::RestoreGroup { group_id }, Pending::RestoreGroup);
            }
            StashCommand::RestoreMember {
                group_id,
                session_id,
            } => {
                self.req(
                    Request::RestoreGroupMember {
                        group_id,
                        session_id,
                    },
                    Pending::RestoreGroupMember,
                );
            }
            StashCommand::RemoveMember {
                group_id,
                session_id,
            } => {
                self.req(
                    Request::RemoveFromGroup {
                        group_id,
                        session_id,
                    },
                    Pending::Groups {
                        ok: Some("Removed from group".into()),
                    },
                );
            }
            StashCommand::MoveMember {
                from_group_id,
                to_group_id,
                session_id,
                position,
            } => {
                self.req(
                    Request::MoveGroupMember {
                        from_group_id: Some(from_group_id),
                        to_group_id,
                        session_id,
                        position,
                        stash_live: true,
                    },
                    Pending::Groups {
                        ok: Some("Moved member".into()),
                    },
                );
            }
            StashCommand::MergeGroups {
                source_group_id,
                target_group_id,
            } => {
                self.req(
                    Request::MergeGroups {
                        source_group_id,
                        target_group_id,
                    },
                    Pending::Groups {
                        ok: Some("Merged groups".into()),
                    },
                );
            }
            StashCommand::AddToGroup {
                group_id,
                session_id,
            } => {
                self.req(
                    Request::AddToGroup {
                        group_id,
                        session_id,
                        position: None,
                        stash_live: true,
                    },
                    Pending::Groups {
                        ok: Some("Added session to group".into()),
                    },
                );
            }
        }
    }

    pub fn backend_summary(&self) -> String {
        let src = match self.backend_source {
            BackendSource::Cli => "CLI override",
            BackendSource::Saved => "saved default",
            BackendSource::Auto => "local auto",
            BackendSource::Temporary => "temporary",
        };
        match &self.backend_target {
            BackendTarget::Auto => format!("Local auto-discovery ({src})"),
            BackendTarget::Explicit { url, .. } => format!("{url} ({src})"),
            BackendTarget::Mock => format!("Mock backend ({src})"),
        }
    }

    pub fn open_backend(&mut self) {
        if self.readonly {
            return;
        }
        let (url, token) = match &self.backend_target {
            BackendTarget::Explicit { url, token } => (Some(url.as_str()), token.as_deref()),
            _ => (None, None),
        };
        self.dialog = Some(Dialog::Backend(BackendDialog::new(
            url,
            token,
            self.backend_summary(),
        )));
    }

    fn open_backend_with_args(&mut self, args: &str) {
        if self.readonly {
            return;
        }
        if args.is_empty() {
            self.open_backend();
            return;
        }
        let tokens = text::split_shell_words(args);
        if tokens.is_empty() {
            self.open_backend();
            return;
        }
        if matches!(tokens[0].as_str(), "auto" | "local") {
            self.switch_backend(BackendTarget::Auto, BackendSource::Temporary);
            return;
        }
        let url = tokens[0].trim().to_string();
        if let Err(e) = ref_client::validate_explicit_url(&url) {
            self.toasts.error(e.to_string());
            return;
        }
        let token = tokens
            .get(1)
            .and_then(|t| crate::prefs::normalize_token(Some(t)));
        self.switch_backend(
            BackendTarget::Explicit { url, token },
            BackendSource::Temporary,
        );
    }

    pub fn handle_backend_action(&mut self, action: BackendAction) {
        if self.readonly {
            return;
        }
        match action {
            BackendAction::Close => self.dialog = None,
            BackendAction::ConnectTemporary { url, token } => {
                self.dialog = None;
                self.switch_backend(
                    BackendTarget::Explicit { url, token },
                    BackendSource::Temporary,
                );
            }
            BackendAction::SaveDefault { url, token } => {
                let prefs = TuiPrefs {
                    backend_url: Some(url.clone()),
                    backend_token: token.clone(),
                    message_window_size: (self.message_window_size != DEFAULT_MESSAGE_WINDOW_SIZE)
                        .then_some(self.message_window_size),
                };
                if let Err(e) = self.save_prefs_file(&prefs) {
                    self.toasts.error(format!("Cannot save preferences: {e}"));
                    return;
                }
                self.dialog = None;
                self.toasts.info("Saved default backend");
                self.switch_backend(BackendTarget::Explicit { url, token }, BackendSource::Saved);
            }
            BackendAction::RestoreLocal => {
                let prefs = TuiPrefs {
                    backend_url: None,
                    backend_token: None,
                    message_window_size: (self.message_window_size != DEFAULT_MESSAGE_WINDOW_SIZE)
                        .then_some(self.message_window_size),
                };
                if let Err(e) = self.save_prefs_file(&prefs) {
                    self.toasts.error(format!("Cannot save preferences: {e}"));
                    return;
                }
                self.dialog = None;
                self.toasts.info("Restored local backend default");
                self.switch_backend(BackendTarget::Auto, BackendSource::Auto);
            }
        }
    }
    fn load_existing_prefs(&self) -> Result<TuiPrefs, String> {
        if let Some(path) = &self.prefs_path {
            return crate::prefs::load_prefs_from(path);
        }
        #[cfg(test)]
        {
            Ok(TuiPrefs::default())
        }
        #[cfg(not(test))]
        {
            crate::prefs::load_prefs()
        }
    }

    fn save_prefs_file(&self, prefs: &TuiPrefs) -> Result<(), String> {
        if let Some(path) = &self.prefs_path {
            return crate::prefs::save_prefs_to(path, prefs);
        }
        #[cfg(test)]
        {
            let _ = prefs;
            Ok(())
        }
        #[cfg(not(test))]
        {
            crate::prefs::save_prefs(prefs)
        }
    }

    fn set_message_window(&mut self, args: &str) {
        if self.readonly {
            return;
        }
        let trimmed = args.trim();
        if trimmed.is_empty() {
            if self.message_window_size == 0 {
                self.toasts.info("Message window: unlimited (0)");
            } else {
                self.toasts.info(format!(
                    "Message window: {} (0 = unlimited)",
                    self.message_window_size
                ));
            }
            return;
        }
        let is_reset =
            trimmed.eq_ignore_ascii_case("reset") || trimmed.eq_ignore_ascii_case("default");
        let next = if is_reset {
            DEFAULT_MESSAGE_WINDOW_SIZE
        } else if let Ok(n) = trimmed.parse::<usize>() {
            n
        } else {
            self.toasts.error("Usage: /window <count|0|reset>");
            return;
        };
        let mut prefs = self.load_existing_prefs().unwrap_or_else(|_| TuiPrefs {
            backend_url: match (&self.backend_target, self.backend_source) {
                (BackendTarget::Explicit { url, .. }, BackendSource::Saved) => Some(url.clone()),
                _ => None,
            },
            backend_token: match (&self.backend_target, self.backend_source) {
                (BackendTarget::Explicit { token, .. }, BackendSource::Saved) => token.clone(),
                _ => None,
            },
            message_window_size: None,
        });
        prefs.message_window_size = (next != DEFAULT_MESSAGE_WINDOW_SIZE).then_some(next);
        if let Err(e) = self.save_prefs_file(&prefs) {
            self.toasts.error(format!("Cannot save preferences: {e}"));
            return;
        }
        self.message_window_size = next;
        for v in self.views.values_mut() {
            v.set_message_window_size(next);
            if next > 0 {
                let eff = v.effective_window_size();
                if v.resident_count() > eff {
                    let keep = if v.chat.follow || v.chat.visible_seq_range.is_none() {
                        v.page_size().min(eff)
                    } else {
                        eff
                    };
                    v.trim_to_tail(keep);
                }
            }
        }
        if next == 0 {
            self.toasts.info("Message window: unlimited (0)");
        } else if is_reset {
            self.toasts.info(format!(
                "Message window reset to {DEFAULT_MESSAGE_WINDOW_SIZE}"
            ));
        } else {
            self.toasts.info(format!("Message window: {next}"));
        }
    }

    fn run_jump_command(&mut self, sid: Option<&str>, args: &str) {
        let Some(sid) = sid else {
            self.toasts.warn("No active session");
            return;
        };
        let arg = args.trim();
        if arg.is_empty() {
            self.toasts.error("Usage: /jump <N|first|last>");
            return;
        }
        let total = self.views.get(sid).map_or(0, |v| v.total_messages);
        if total == 0 {
            self.toasts.warn("No messages to jump to");
            return;
        }
        let target = if arg.eq_ignore_ascii_case("first") || arg.eq_ignore_ascii_case("top") {
            1
        } else if arg.eq_ignore_ascii_case("last") || arg.eq_ignore_ascii_case("end") {
            total
        } else if let Ok(n) = arg.parse::<u64>() {
            if n == 0 || n > total {
                self.toasts
                    .error(format!("Message index out of range (1..={total})"));
                return;
            }
            n
        } else {
            self.toasts.error("Usage: /jump <N|first|last>");
            return;
        };
        self.jump_to_message(sid, target);
    }

    pub fn jump_to_message(&mut self, sid: &str, target_1based: u64) {
        enum Plan {
            Done,
            Fetch {
                generation: u64,
                start: u64,
                end: u64,
                limit: u32,
                target_seq: u64,
                follow: bool,
            },
        }
        let Some(plan) = self.views.get_mut(sid).and_then(|v| {
            v.jump_probe = None;
            if v.total_messages == 0 {
                return None;
            }
            let target_1based = target_1based.clamp(1, v.total_messages);
            let target_seq = target_1based - 1;
            if target_1based == v.total_messages && !v.has_newer() {
                v.pending_jump_seq = None;
                v.chat.scroll_to_bottom(true);
                return Some(Plan::Done);
            }
            if target_seq >= v.loaded_start && target_seq < v.loaded_end() {
                v.range_due = None;
                if let Some(row_off) = v.chat.offset_for_seq(target_seq)
                    && v.chat.area.height > 0
                {
                    v.pending_jump_seq = None;
                    v.chat.scroll_to_offset(row_off);
                } else {
                    v.pending_jump_seq = Some(target_seq);
                    v.chat.follow = false;
                }
                return Some(Plan::Done);
            }
            let page = v.page_size() as u64;
            let total = v.total_messages;
            let follow = target_1based == total;
            let (start, end) = if follow {
                (total.saturating_sub(page), total)
            } else {
                let half = page / 2;
                let s = target_seq.saturating_sub(half);
                let e = (s + page).min(total);
                (e.saturating_sub(page), e)
            };
            v.range_due = None;
            if v.range_pending.is_some() {
                v.history_gen += 1;
                v.range_pending = None;
            }
            let generation = v.history_gen;
            Some(Plan::Fetch {
                generation,
                start,
                end,
                limit: page as u32,
                target_seq,
                follow,
            })
        }) else {
            return;
        };
        if let Plan::Fetch {
            generation,
            start,
            end,
            limit,
            target_seq,
            follow,
        } = plan
            && self.req(
                Request::Messages {
                    session_id: sid.to_string(),
                    before: None,
                    start_seq: Some(start),
                    end_seq: Some(end),
                    limit: Some(limit),
                },
                Pending::MessagesRange {
                    sid: sid.to_string(),
                    generation,
                    start_seq: start as usize,
                    end_seq: end as usize,
                    kind: RangeKind::Jump {
                        target_seq: Some(target_seq),
                        follow,
                        retried: false,
                    },
                },
            )
            && let Some(v) = self.views.get_mut(sid)
            && v.history_gen == generation
        {
            v.range_pending = Some((generation, start as usize, end as usize));
        }
    }

    pub fn scroll_to_latest(&mut self, sid: &str, animate: bool) {
        let needs_fetch = self
            .views
            .get(sid)
            .is_some_and(|v| v.has_newer() && self.connected);
        if needs_fetch {
            let total = self.views[sid].total_messages;
            self.jump_to_message(sid, total);
        } else if let Some(v) = self.views.get_mut(sid) {
            v.pending_jump_seq = None;
            v.chat.scroll_to_bottom(animate);
        }
    }

    pub fn switch_backend(&mut self, target: BackendTarget, source: BackendSource) {
        if self.readonly {
            return;
        }
        let label = match &target {
            BackendTarget::Auto => "local backend".to_string(),
            BackendTarget::Explicit { url, .. } => url.clone(),
            BackendTarget::Mock => "mock backend".to_string(),
        };
        self.current = None;
        self.views.clear();
        self.live.clear();
        self.history_list.clear();
        self.history_loaded = false;
        self.history_inflight = false;
        self.history_page_inflight = false;
        self.history_dialog_gen = self.history_dialog_gen.wrapping_add(1);
        self.history_filtered = None;
        self.sessions_due = None;
        self.attaching.clear();
        self.restore_offer = None;
        self.restore_deferred = Vec::new();
        self.groups.clear();
        self.groups_loaded = false;
        self.config = None;
        self.pending.clear();
        self.expand_batches.clear();
        self.perm = None;
        self.question = None;
        self.mcp.clear();
        self.mcp_loaded = false;
        self.mcp_fallback = false;
        self.mcp_inflight = false;
        self.mcp_poll_at = None;
        self.dir_cache.clear();
        self.dirs_inflight.clear();
        self.bin_cache.clear();
        self.bins_inflight.clear();
        self.shell_complete_cache.clear();
        self.shell_complete_inflight.clear();
        self.shell_complete_errors.clear();
        self.files_inflight = false;
        self.files_want = None;
        self.files_due = None;
        self.invalidate_releases_cache();
        self.releases_browser = None;
        self.releases_browser_gen = self.releases_browser_gen.wrapping_add(1);
        self.release_notes_gen = self.release_notes_gen.wrapping_add(1);
        self.update_status = None;
        self.deferred = None;
        self.watch = Watch::default();
        self.status_jump_rect = None;
        self.status_update_rect = None;
        self.restore_rects = None;
        self.mode = Mode::Chat;
        self.clear_autocomplete();
        self.exit_shell_mode();
        self.clear_selection();
        self.clear_scrub();
        self.connected = false;
        self.ever_connected = false;
        self.refused = None;
        self.backend_too_old = None;
        self.net_status = Some(format!("Connecting to {label}…"));
        self.backend_target = target.clone();
        self.backend_source = source;
        self.client.switch_target(target);
    }

    pub fn cycle_watch_filter(&mut self) {
        let parents = self.watch_direct_parents();
        match &self.watch.filter {
            CreatorFilter::All => {
                let focus_parent = self
                    .watch
                    .focus
                    .as_deref()
                    .and_then(|id| self.live.iter().find(|s| s.id == id))
                    .and_then(|s| {
                        crate::ui::split::direct_parent(s, &self.live, &self.history_list)
                    });
                self.watch.pending_parent = focus_parent;
                self.watch.filter = CreatorFilter::UserCreated;
            }
            CreatorFilter::UserCreated => {
                let picked = self
                    .watch
                    .pending_parent
                    .take()
                    .or_else(|| parents.into_iter().next());
                self.watch.filter = match picked {
                    Some((id, label)) => CreatorFilter::ByCreator { id, label },
                    None => CreatorFilter::All,
                };
            }
            CreatorFilter::ByCreator { id, .. } => {
                let pos = parents.iter().position(|(pid, _)| pid == id);
                let next = pos.and_then(|i| parents.get(i + 1).cloned());
                self.watch.filter = match next {
                    Some((pid, label)) => CreatorFilter::ByCreator { id: pid, label },
                    None => CreatorFilter::All,
                };
            }
        }
        self.watch.page = 0;
        self.clear_scrub();
        self.sync_watch();
    }

    pub fn watch_filter_pill(&self) -> (String, bool) {
        match &self.watch.filter {
            CreatorFilter::All => (" All ".to_string(), false),
            CreatorFilter::UserCreated => (" User-created ".to_string(), true),
            CreatorFilter::ByCreator { label, .. } => {
                (format!(" By {} ", text::truncate(label, 16)), true)
            }
        }
    }

    fn watch_direct_parents(&self) -> Vec<(String, String)> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for s in &self.live {
            if !s.live
                || (!self.readonly && s.attached != 0)
                || self.current.as_deref() == Some(s.id.as_str())
            {
                continue;
            }
            if let Some((pid, label)) =
                crate::ui::split::direct_parent(s, &self.live, &self.history_list)
                && seen.insert(pid.clone())
            {
                out.push((pid, label));
            }
        }
        out.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
        out
    }

    fn apply_model(
        &mut self,
        sid: Option<&str>,
        mut m: ModelRef,
        explicit_variant: Option<String>,
    ) {
        if let Some(v) = explicit_variant {
            m.variant = (!v.is_empty()).then_some(v);
        } else {
            let cur_var = match sid.and_then(|id| self.views.get(id)) {
                Some(v) => v.info.model.variant.clone(),
                None => self
                    .draft
                    .variant
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .or_else(|| self.draft.model.as_ref().and_then(|dm| dm.variant.clone())),
            };
            let supports = find_model(self.models(), &m)
                .is_some_and(|x| cur_var.as_ref().is_some_and(|v| x.variants.contains(v)));
            if supports {
                m.variant = cur_var;
            }
        }
        let name = self.model_display(&m);
        let Some(sid) = sid else {
            self.draft.variant = Some(m.variant.clone().unwrap_or_default());
            self.draft.model = Some(m);
            self.toasts.info(format!("Model: {name}"));
            return;
        };
        if let Some(v) = self.views.get_mut(sid) {
            v.info.model = m.clone();
        }
        self.req(
            Request::SetModel {
                session_id: sid.to_string(),
                model: m,
            },
            Pending::Simple {
                ok: format!("Model: {name}"),
            },
        );
    }

    fn apply_agent(&mut self, sid: Option<&str>, agent: &str, toast: bool) {
        let agent_model = self
            .config
            .as_ref()
            .and_then(|c| c.agents.iter().find(|a| a.name == agent))
            .and_then(|a| a.model.clone());
        let Some(sid) = sid else {
            self.draft.agent = Some(agent.to_string());
            if let Some(m) = agent_model {
                self.draft.model = Some(m);
                self.draft.variant = None;
            }
            if toast {
                self.toasts.info(format!("Agent: {agent}"));
            }
            return;
        };
        if let Some(v) = self.views.get_mut(sid) {
            v.info.agent = agent.to_string();
            if let Some(m) = agent_model {
                v.info.model = m;
            }
        }
        let ok = if toast {
            format!("Agent: {agent}")
        } else {
            String::new()
        };
        self.req(
            Request::SetAgent {
                session_id: sid.to_string(),
                agent: agent.to_string(),
            },
            Pending::Simple { ok },
        );
    }
    fn switch_model_by_query(&mut self, target_sid: Option<String>, raw_args: &str) {
        let (q, explicit_var) = match raw_args.split_once('#') {
            Some((a, b)) => (a.trim(), Some(b.trim())),
            None => (raw_args.trim(), None),
        };
        let lq = q.to_lowercase();
        let models = self.models().to_vec();
        let exact_key: Vec<&ref_proto::ModelInfo> = models
            .iter()
            .filter(|m| format!("{}/{}", m.provider, m.id).eq_ignore_ascii_case(q))
            .collect();
        let matched: Vec<&ref_proto::ModelInfo> = if !exact_key.is_empty() {
            exact_key
        } else {
            let exact_id: Vec<&ref_proto::ModelInfo> = models
                .iter()
                .filter(|m| m.id.eq_ignore_ascii_case(q) || m.name.eq_ignore_ascii_case(q))
                .collect();
            if !exact_id.is_empty() {
                exact_id
            } else {
                let sub: Vec<&ref_proto::ModelInfo> = models
                    .iter()
                    .filter(|m| {
                        m.id.to_lowercase().contains(&lq)
                            || m.name.to_lowercase().contains(&lq)
                            || format!("{}/{}", m.provider, m.id)
                                .to_lowercase()
                                .contains(&lq)
                    })
                    .collect();
                if !sub.is_empty() { sub } else { Vec::new() }
            }
        };
        match matched.as_slice() {
            [m] => {
                let var = match explicit_var {
                    Some(v)
                        if v.is_empty()
                            || v.eq_ignore_ascii_case("default")
                            || v.eq_ignore_ascii_case("none") =>
                    {
                        Some(String::new())
                    }
                    Some(v) => match m.variants.iter().find(|mv| mv.eq_ignore_ascii_case(v)) {
                        Some(found) => Some(found.clone()),
                        None => {
                            self.toasts
                                .warn(format!("Model {} has no variant \"{v}\"", m.id));
                            return;
                        }
                    },
                    None => None,
                };
                let mref = ModelRef {
                    provider: m.provider.clone(),
                    model: m.id.clone(),
                    variant: None,
                };
                self.apply_model(target_sid.as_deref(), mref, var);
            }
            [] => self.toasts.warn(format!("No model matching \"{q}\"")),
            _ => self.open_models_for(target_sid, Some(q)),
        }
    }

    fn switch_agent_by_query(&mut self, target_sid: Option<String>, q: &str) {
        let lq = q.trim().to_lowercase();
        let agents = self.agents().to_vec();
        if let Some(a) = agents.iter().find(|a| a.name.eq_ignore_ascii_case(&lq)) {
            self.apply_agent(target_sid.as_deref(), &a.name, true);
            return;
        }
        let pfx: Vec<&ref_proto::AgentInfo> = agents
            .iter()
            .filter(|a| a.name.to_lowercase().starts_with(&lq))
            .collect();
        match pfx.as_slice() {
            [a] => {
                self.apply_agent(target_sid.as_deref(), &a.name, true);
            }
            [] => self.toasts.warn(format!("Unknown agent \"{}\"", q.trim())),
            _ => self.open_agents_for(target_sid, Some(q.trim())),
        }
    }

    fn set_variant_by_query(&mut self, target_sid: Option<&str>, raw: &str) {
        let q = raw.trim();
        let is_default = q.eq_ignore_ascii_case("default") || q.eq_ignore_ascii_case("none");
        let Some(sid) = target_sid else {
            if is_default {
                self.apply_draft_variant(None);
                return;
            }
            let cur_model = self.effective_draft_model();
            let variant = if let Some(m) = cur_model
                .as_ref()
                .and_then(|m| find_model(self.models(), m))
            {
                if m.variants.is_empty() {
                    self.toasts.info("This model has no variants");
                    return;
                }
                match m.variants.iter().find(|v| v.eq_ignore_ascii_case(q)) {
                    Some(v) => v.clone(),
                    None => {
                        self.toasts.warn(format!(
                            "Unknown variant \"{q}\" (available: default, {})",
                            m.variants.join(", ")
                        ));
                        return;
                    }
                }
            } else {
                q.to_string()
            };
            self.apply_draft_variant(Some(variant));
            return;
        };
        if is_default {
            self.req(
                Request::SetVariant {
                    session_id: sid.to_string(),
                    variant: Some(String::new()),
                },
                Pending::Variant,
            );
            return;
        }
        let cur_model = self.views.get(sid).map(|v| v.info.model.clone());
        let variant = if let Some(m) = cur_model
            .as_ref()
            .and_then(|m| find_model(self.models(), m))
        {
            if m.variants.is_empty() {
                self.toasts.info("This model has no variants");
                return;
            }
            match m.variants.iter().find(|v| v.eq_ignore_ascii_case(q)) {
                Some(v) => v.clone(),
                None => {
                    self.toasts.warn(format!(
                        "Unknown variant \"{q}\" (available: default, {})",
                        m.variants.join(", ")
                    ));
                    return;
                }
            }
        } else {
            q.to_string()
        };
        self.req(
            Request::SetVariant {
                session_id: sid.to_string(),
                variant: Some(variant),
            },
            Pending::Variant,
        );
    }

    pub(crate) fn switch_to_session(&mut self, sid: &str) {
        if self.readonly {
            if self.live.iter().any(|s| s.live && s.id == sid) {
                self.zoom(sid);
            } else {
                self.toasts.warn("Session is not live");
            }
            return;
        }
        if self.current.as_deref() != Some(sid) {
            self.attach_fg(sid);
        } else if self.mode == Mode::Watch {
            self.resume_current();
        }
    }

    pub(crate) fn switch_to_session_target(&mut self, sid: &str, target: Option<JumpTarget>) {
        self.switch_to_session(sid);
        let Some(target) = target else {
            if let Some(v) = self.views.get_mut(sid) {
                v.pending_jump_target = None;
                v.jump_probe = None;
            }
            return;
        };
        let ready = {
            let Some(v) = self.views.get_mut(sid) else {
                return;
            };
            v.pending_jump_target = Some(target);
            v.jump_probe = None;
            v.loaded && !self.attaching.contains(sid)
        };
        if ready {
            self.resolve_pending_jump_target(sid);
        }
    }

    fn resolve_pending_jump_target(&mut self, sid: &str) {
        enum Action {
            Done,
            Jump(u64),
            StartProbe(JumpProbeState),
        }
        let Some(action) = self.views.get_mut(sid).and_then(|v| {
            let target = v.pending_jump_target.take()?;
            v.jump_probe = None;
            match &target {
                JumpTarget::Seq(seq) => Some(Action::Jump(seq + 1)),
                JumpTarget::MessageId(id) => {
                    if id.is_empty() {
                        return Some(Action::Done);
                    }
                    if let Some(local) = v.find(id) {
                        let seq = v.loaded_start + local as u64;
                        return Some(Action::Jump(seq + 1));
                    }
                    if let Some(seq) = v.older_meta.iter().find(|m| m.id == *id).map(|m| m.seq) {
                        return Some(Action::Jump(seq + 1));
                    }
                    if v.older_meta.is_empty() && v.loaded_start > 0 {
                        return Some(Action::StartProbe(JumpProbeState {
                            target,
                            candidates: None,
                            next_end: v.loaded_start,
                            probes_sent: 0,
                            force_single: None,
                        }));
                    }
                    Some(Action::Done)
                }
                JumpTarget::ToolMatch { kind, needle } => {
                    if needle.is_empty() {
                        return Some(Action::Done);
                    }
                    if let Some(seq) =
                        find_matching_tool_seq(v.loaded_start, &v.messages, *kind, needle)
                    {
                        return Some(Action::Jump(seq + 1));
                    }
                    if v.loaded_start == 0 {
                        return Some(Action::Done);
                    }
                    if !v.older_meta.is_empty() {
                        let mut cands: Vec<u64> = v
                            .older_meta
                            .iter()
                            .filter(|m| {
                                m.seq < v.loaded_start
                                    && m.role == Role::Assistant
                                    && m.parts.iter().any(|p| {
                                        p.kind == ref_proto::PART_KIND_TOOL
                                            && tool_matches_kind(p.tool.as_deref(), *kind)
                                    })
                            })
                            .map(|m| m.seq)
                            .collect();
                        cands.sort_unstable_by(|a, b| b.cmp(a));
                        cands.dedup();
                        if cands.is_empty() {
                            return Some(Action::Done);
                        }
                        return Some(Action::StartProbe(JumpProbeState {
                            target,
                            candidates: Some(cands),
                            next_end: v.loaded_start,
                            probes_sent: 0,
                            force_single: None,
                        }));
                    }
                    Some(Action::StartProbe(JumpProbeState {
                        target,
                        candidates: None,
                        next_end: v.loaded_start,
                        probes_sent: 0,
                        force_single: None,
                    }))
                }
            }
        }) else {
            return;
        };
        match action {
            Action::Done => {}
            Action::Jump(target_1based) => self.jump_to_message(sid, target_1based),
            Action::StartProbe(probe) => {
                if let Some(v) = self.views.get_mut(sid) {
                    v.jump_probe = Some(probe);
                }
                self.send_next_jump_probe(sid);
            }
        }
    }

    fn send_next_jump_probe(&mut self, sid: &str) {
        let Some((generation, start, end, limit)) = self.views.get_mut(sid).and_then(|v| {
            let page = (v.page_size() as u64).max(1);
            let (start, end) = {
                let probe = v.jump_probe.as_mut()?;
                if probe.probes_sent >= MAX_JUMP_PROBES {
                    v.jump_probe = None;
                    return None;
                }
                let (start, end) = if let Some(cands) = &probe.candidates {
                    let Some(&cand) = cands.first() else {
                        v.jump_probe = None;
                        return None;
                    };
                    if probe.force_single == Some(cand) {
                        (cand, cand + 1)
                    } else {
                        let end = cand + 1;
                        let start = end.saturating_sub(page);
                        (start, end)
                    }
                } else {
                    if probe.next_end == 0 {
                        v.jump_probe = None;
                        return None;
                    }
                    let end = probe.next_end;
                    let start = end.saturating_sub(page);
                    probe.next_end = start;
                    (start, end)
                };
                probe.probes_sent += 1;
                probe.force_single = None;
                (start, end)
            };
            v.range_due = None;
            if v.range_pending.is_some() {
                v.history_gen += 1;
                v.range_pending = None;
            }
            Some((v.history_gen, start, end, page as u32))
        }) else {
            return;
        };
        if self.req(
            Request::Messages {
                session_id: sid.to_string(),
                before: None,
                start_seq: Some(start),
                end_seq: Some(end),
                limit: Some(limit),
            },
            Pending::MessagesRange {
                sid: sid.to_string(),
                generation,
                start_seq: start as usize,
                end_seq: end as usize,
                kind: RangeKind::JumpProbe,
            },
        ) && let Some(v) = self.views.get_mut(sid)
            && v.history_gen == generation
        {
            v.range_pending = Some((generation, start as usize, end as usize));
        }
    }

    fn switch_session_by_query(&mut self, raw: &str, history_checked: bool) {
        let q = raw.trim().trim_matches(|c| c == '"' || c == '\'');
        let mut all: Vec<SessionInfo> = self.live.iter().filter(|s| s.live).cloned().collect();
        let live_ids: HashSet<String> = all.iter().map(|s| s.id.clone()).collect();
        for h in &self.history_list {
            if !live_ids.contains(&h.id) {
                all.push(h.clone());
            }
        }
        if let Some(s) = all.iter().find(|s| s.id == q || s.name == q) {
            let sid = s.id.clone();
            self.switch_to_session(&sid);
            return;
        }
        let lq = q.to_lowercase();
        let ci_exact: Vec<&SessionInfo> = all
            .iter()
            .filter(|s| s.id.to_lowercase() == lq || s.name.to_lowercase() == lq)
            .collect();
        if let [s] = ci_exact.as_slice() {
            let sid = s.id.clone();
            self.switch_to_session(&sid);
            return;
        }
        if !history_checked && !self.history_loaded && self.connected {
            if let Some(p) = self
                .pending
                .values_mut()
                .find(|p| matches!(p, Pending::HistoryBg | Pending::SwitchSession { .. }))
            {
                *p = Pending::SwitchSession {
                    query: q.to_string(),
                };
                return;
            }
            self.history_inflight = true;
            self.req(
                Request::ListHistory {
                    cwd: None,
                    limit: Some(HISTORY_LIST_LIMIT),
                    offset: None,
                    exclude_live: None,
                    creator: None,
                    query: None,
                },
                Pending::SwitchSession {
                    query: q.to_string(),
                },
            );
            return;
        }
        let sub: Vec<&SessionInfo> = if !ci_exact.is_empty() {
            ci_exact
        } else {
            all.iter()
                .filter(|s| {
                    s.name.to_lowercase().contains(&lq)
                        || s.id.to_lowercase().contains(&lq)
                        || s.title.to_lowercase().contains(&lq)
                })
                .collect()
        };
        match sub.as_slice() {
            [s] => {
                let sid = s.id.clone();
                self.switch_to_session(&sid);
            }
            [] => self.toasts.warn(format!("No session matching \"{q}\"")),
            _ => self.open_sessions_filtered(Some(q)),
        }
    }

    fn pin_session_by_query(&mut self, raw: &str, history_checked: bool) {
        let q = raw.trim().trim_matches(|c| c == '"' || c == '\'');
        let mut all: Vec<SessionInfo> = self.live.iter().filter(|s| s.live).cloned().collect();
        let live_ids: HashSet<String> = all.iter().map(|s| s.id.clone()).collect();
        for h in &self.history_list {
            if !live_ids.contains(&h.id) {
                all.push(h.clone());
            }
        }
        if let Some(s) = all.iter().find(|s| s.id == q || s.name == q) {
            let sid = s.id.clone();
            let pinned = s.pinned_at.is_some();
            self.toggle_pin_session(&sid, pinned);
            return;
        }
        let lq = q.to_lowercase();
        let ci_exact: Vec<&SessionInfo> = all
            .iter()
            .filter(|s| s.id.to_lowercase() == lq || s.name.to_lowercase() == lq)
            .collect();
        if let [s] = ci_exact.as_slice() {
            let sid = s.id.clone();
            let pinned = s.pinned_at.is_some();
            self.toggle_pin_session(&sid, pinned);
            return;
        }
        if !history_checked && !self.history_loaded && self.connected {
            if let Some(p) = self
                .pending
                .values_mut()
                .find(|p| matches!(p, Pending::HistoryBg))
            {
                *p = Pending::PinSession {
                    query: q.to_string(),
                };
                return;
            }
            self.history_inflight = true;
            self.req(
                Request::ListHistory {
                    cwd: None,
                    limit: Some(HISTORY_LIST_LIMIT),
                    offset: None,
                    exclude_live: None,
                    creator: None,
                    query: None,
                },
                Pending::PinSession {
                    query: q.to_string(),
                },
            );
            return;
        }
        if ci_exact.len() > 1 {
            self.toasts.warn(format!("Multiple sessions match \"{q}\""));
        } else {
            self.toasts.warn(format!("No session matching \"{q}\""));
        }
    }

    /// `/close-session [s1 s2 ...]`: picker without args, else closes one or more live sessions.
    fn close_by_name(&mut self, args: &str) {
        if args.is_empty() {
            self.open_close_picker();
            return;
        }
        let tokens = text::split_shell_words(args);
        if tokens.is_empty() {
            self.open_close_picker();
            return;
        }
        if tokens.len() == 1 {
            match match_session(&self.live, &tokens[0]) {
                Ok(s) => {
                    let sid = s.id.clone();
                    self.close_confirmed(&sid, "run the command again");
                }
                Err(e) => self.toasts.warn(e),
            }
            return;
        }
        let mut sids = Vec::new();
        for tok in &tokens {
            match match_session(&self.live, tok) {
                Ok(s) => {
                    if !sids.contains(&s.id) {
                        sids.push(s.id.clone());
                    }
                }
                Err(e) => self.toasts.warn(e),
            }
        }
        for sid in sids {
            self.close_confirmed(&sid, "run the command again");
        }
    }

    pub fn toggle_watch(&mut self) {
        if self.readonly {
            return;
        }
        match self.mode {
            Mode::Chat => {
                self.mode = Mode::Watch;
                self.set_watch_focus(None);
                self.watch.drag_tile = None;
                self.clear_scrub();
                self.clear_autocomplete();
                self.clear_selection();
                if let Some(v) = self.cur_mut()
                    && !v.is_window_unlimited()
                {
                    let keep = v.page_size();
                    v.trim_to_tail(keep);
                }
                // Subscribes to all sessions; the current session stays foreground (hidden).
                self.sync_watch();
            }
            Mode::Watch => {
                if self.current.is_some() {
                    self.resume_current();
                } else {
                    self.toasts
                        .info("No foreground session — use ctrl+o to zoom a tile or /new");
                }
            }
        }
    }

    /// Leaving split view: back to the current session.
    fn resume_current(&mut self) {
        let Some(sid) = self.current.clone() else {
            return;
        };
        self.mode = Mode::Chat;
        self.clear_selection();
        self.clear_scrub();
        self.clear_autocomplete();
        if !self.views.contains_key(&sid) {
            self.attach_fg(&sid);
        }
        self.sync_watch();
    }

    /// Zoom a tile: attach it as foreground (or open read-only zoomed view in observer mode).
    pub fn zoom(&mut self, sid: &str) {
        if self.readonly {
            let Some(info) = self.live.iter().find(|s| s.live && s.id == sid).cloned() else {
                self.toasts.warn("Session is not live");
                return;
            };
            let sid = info.id.clone();
            self.clear_selection();
            self.clear_scrub();
            self.clear_autocomplete();
            self.watch.zoom = Some(sid.clone());
            self.set_watch_focus(Some(sid.clone()));
            if !self.views.contains_key(&sid) && !self.attaching.contains(&sid) {
                let window_size = self.message_window_size;
                self.views.insert(
                    sid.clone(),
                    SessionView::new(info, false).with_message_window_size(window_size),
                );
                self.send_attach(sid, false);
            }
            return;
        }
        let sid = sid.to_string();
        self.clear_selection();
        self.clear_autocomplete();
        if let Some(v) = self.views.get_mut(&sid) {
            v.foreground = true;
        }
        self.attach_fg(&sid);
        self.sync_watch();
    }

    /// Exits observer zoomed view back to the split grid.
    pub fn unzoom(&mut self) {
        self.watch.zoom = None;
        self.clear_selection();
        self.clear_scrub();
    }

    /// Enter in the main editor.
    pub fn submit(&mut self) {
        if self.readonly {
            return;
        }
        let raw = self.editor.text.clone();
        let trimmed = raw.trim();
        if trimmed.is_empty() && self.editor.images.is_empty() {
            return;
        }
        self.clear_autocomplete();
        if self.shell_mode {
            let cmd = trimmed.to_string();
            self.push_history(&format!("!{cmd}"));
            self.editor.clear();
            self.exit_shell_mode();
            match self.current.clone() {
                Some(sid) if self.views.get(&sid).is_some_and(|v| !v.closed) => {
                    // Like a prompt: a view still waiting for the restore offer attaches
                    // first, so the command reaches a live session.
                    let deferred = self.restore_deferred.iter().any(|(d, _)| *d == sid);
                    if deferred && self.connected {
                        self.send_attach(sid.clone(), true);
                    }
                    self.req(
                        Request::Shell {
                            session_id: sid,
                            command: cmd,
                        },
                        Pending::Simple { ok: String::new() },
                    );
                }
                _ => self.create_session(Some(PostCreate::Shell(cmd))),
            }
            return;
        }
        if matches!(trimmed, "exit" | "quit" | ":q") {
            self.quit = true;
            return;
        }
        let leading_ws = raw.len() - raw.trim_start().len();
        let first_is_bound = self.editor.commands.iter().any(|c| c.start == leading_ws);
        if !first_is_bound && let Some(rest) = trimmed.strip_prefix('/') {
            let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            if let Some(c) = find_cmd(name) {
                self.push_history(trimmed);
                self.editor.clear();
                self.run_command(c.name, args);
                return;
            }
            if self.editor.commands.is_empty()
                && self.editor.images.is_empty()
                && !raw.contains('\n')
                && is_single_slash_token(trimmed)
                && find_custom_cmd(self.config.as_ref(), name).is_none()
            {
                self.warn_unknown_command(name);
                return;
            }
        }
        self.push_history(&raw);
        let sub = self.editor.submit();
        if sub.commands.is_empty() {
            let images = sub.images.into_iter().map(|(i, _)| i).collect();
            self.submit_prompt_text(sub.text, images);
        } else {
            let sid = self.current.clone();
            self.expand_submission(sid, sub);
        }
    }

    /// Submits the input of focused split-view tile `tile`. Returns true if handled as a command/shell/typo.
    pub fn submit_tile_command(&mut self, tile: &str) -> bool {
        if self.readonly {
            return false;
        }
        let (raw, has_images, first_is_bound, has_commands) = {
            let Some(ed) = self.watch.inputs.get(tile) else {
                return false;
            };
            let leading_ws = ed.text.len() - ed.text.trim_start().len();
            (
                ed.text.clone(),
                !ed.images.is_empty(),
                ed.commands.iter().any(|c| c.start == leading_ws),
                !ed.commands.is_empty(),
            )
        };
        let in_shell = self.watch.shell_modes.contains(tile);
        let trimmed = raw.trim();
        let shell_cmd = if in_shell {
            Some(trimmed)
        } else {
            trimmed.strip_prefix('!').map(str::trim)
        };
        if let Some(cmd_str) = shell_cmd
            && !has_images
        {
            if cmd_str.is_empty() {
                return in_shell;
            }
            let cmd_str = cmd_str.to_string();
            self.push_history(&format!("!{cmd_str}"));
            if let Some(ed) = self.watch.inputs.get_mut(tile) {
                ed.clear();
            }
            self.exit_watch_shell_mode(tile);
            self.clear_autocomplete();
            self.clear_shell_complete_cache();
            self.req(
                Request::Shell {
                    session_id: tile.to_string(),
                    command: cmd_str,
                },
                Pending::Simple { ok: String::new() },
            );
            return true;
        }
        if !first_is_bound && let Some(rest) = trimmed.strip_prefix('/') {
            let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            if let Some(c) = find_cmd(name) {
                self.clear_autocomplete();
                self.push_history(trimmed);
                if let Some(ed) = self.watch.inputs.get_mut(tile) {
                    ed.clear();
                }
                let args = args.to_string();
                self.run_command_for(Some(tile.to_string()), c.name, &args);
                return true;
            }
            if !has_commands
                && !has_images
                && !raw.contains('\n')
                && is_single_slash_token(trimmed)
                && find_custom_cmd(self.config.as_ref(), name).is_none()
            {
                self.warn_unknown_command(name);
                return true;
            }
        }
        if has_commands {
            self.clear_autocomplete();
            self.push_history(&raw);
            if let Some(sub) = self.watch.inputs.get_mut(tile).map(Editor::submit) {
                self.expand_submission(Some(tile.to_string()), sub);
            }
            return true;
        }
        false
    }

    fn expand_custom_command(&mut self, sid: Option<String>, name: &str, args: &str) {
        let cwd = self.cwd_of(sid.as_deref());
        self.req(
            Request::ExpandCommand {
                name: name.to_string(),
                args: args.to_string(),
                cwd,
            },
            Pending::Expand {
                sid,
                images: Vec::new(),
            },
        );
    }

    fn expand_submission(&mut self, sid: Option<String>, sub: crate::ui::editor::Submit) {
        let images: Vec<ImageData> = sub.images.into_iter().map(|(i, _)| i).collect();
        let commands = sub.commands;
        if commands.is_empty() {
            self.send_expanded_prompt(sid, sub.text, images);
            return;
        }
        let cwd = self.cwd_of(sid.as_deref());
        if commands.len() == 1 && sub.text[..commands[0].start].trim().is_empty() {
            let cmd = &commands[0];
            let args = sub.text[cmd.end..].trim();
            self.req(
                Request::ExpandCommand {
                    name: cmd.name.clone(),
                    args: args.to_string(),
                    cwd,
                },
                Pending::Expand { sid, images },
            );
            return;
        }
        if !self.connected {
            self.toasts.warn(NOT_CONNECTED);
            return;
        }
        let batch_id = self.next_id;
        self.next_id += 1;
        let count = commands.len();
        self.expand_batches.insert(
            batch_id,
            PendingExpandBatch {
                sid,
                raw_text: sub.text,
                images,
                spans: commands.clone(),
                results: vec![None; count],
                remaining: count,
                failed: false,
            },
        );
        for (index, cmd) in commands.into_iter().enumerate() {
            let cmd_name = cmd.name;
            if !self.req(
                Request::ExpandCommand {
                    name: cmd_name.clone(),
                    args: String::new(),
                    cwd: cwd.clone(),
                },
                Pending::ExpandBatch { batch_id, index },
            ) {
                self.fail_expand_batch(batch_id, format!("Failed to send /{cmd_name} expansion"));
            }
        }
    }

    fn finish_expand_batch_item(&mut self, batch_id: u64, index: usize, text: String) {
        let done = {
            let Some(batch) = self.expand_batches.get_mut(&batch_id) else {
                return;
            };
            if index < batch.results.len() {
                batch.results[index] = Some(text);
            }
            batch.remaining = batch.remaining.saturating_sub(1);
            batch.remaining == 0
        };
        if !done {
            return;
        }
        let Some(batch) = self.expand_batches.remove(&batch_id) else {
            return;
        };
        if batch.failed {
            return;
        }
        let mut out = String::with_capacity(batch.raw_text.len());
        let mut cursor = 0usize;
        for (span, expanded) in batch.spans.iter().zip(batch.results) {
            if span.start >= cursor && span.end <= batch.raw_text.len() {
                out.push_str(&batch.raw_text[cursor..span.start]);
                out.push_str(expanded.as_deref().unwrap_or(""));
                cursor = span.end;
            }
        }
        out.push_str(&batch.raw_text[cursor..]);
        if out.trim().is_empty() && batch.images.is_empty() {
            self.toasts.warn("Command expanded to nothing");
            return;
        }
        self.send_expanded_prompt(batch.sid, out, batch.images);
    }

    fn fail_expand_batch(&mut self, batch_id: u64, msg: String) {
        self.toasts.error(msg);
        if let Some(batch) = self.expand_batches.get_mut(&batch_id) {
            batch.failed = true;
            batch.remaining = batch.remaining.saturating_sub(1);
            if batch.remaining == 0 {
                self.expand_batches.remove(&batch_id);
            }
        }
    }

    fn send_expanded_prompt(&mut self, sid: Option<String>, text: String, images: Vec<ImageData>) {
        match sid {
            Some(s) if self.views.get(&s).is_some_and(|v| !v.closed) => {
                self.send_prompt(&s, text, images);
            }
            Some(_) => {
                self.toasts.warn("Target session is no longer available");
            }
            None => self.create_session(Some(PostCreate::Prompt(text, images))),
        }
    }

    fn warn_unknown_command(&mut self, name: &str) {
        match self.suggest_command(name) {
            Some(s) => self
                .toasts
                .warn(format!("Unknown command /{name} — did you mean /{s}?")),
            None => self.toasts.warn(format!("Unknown command /{name}")),
        }
    }

    fn suggest_command(&self, typed: &str) -> Option<String> {
        let tl = typed.to_lowercase();
        let mut candidates: Vec<(String, String)> = Vec::new();
        for c in COMMANDS {
            candidates.push((c.name.to_string(), c.name.to_string()));
            for &al in c.aliases {
                candidates.push((al.to_string(), c.name.to_string()));
            }
        }
        if let Some(cfg) = &self.config {
            for c in &cfg.commands {
                candidates.push((c.name.clone(), c.name.clone()));
            }
        }
        // 1. Prefix match (prefer shortest extra suffix).
        if let Some((_, canon)) = candidates
            .iter()
            .filter(|(cand, _)| cand.to_lowercase().starts_with(&tl))
            .min_by_key(|(cand, _)| cand.len())
        {
            return Some(canon.clone());
        }
        // 2. Damerau-Levenshtein edit distance.
        let max_dist = if tl.chars().count() >= TYPO_LONG_WORD_CHARS {
            TYPO_MAX_DIST_LONG
        } else {
            TYPO_MAX_DIST_SHORT
        };
        candidates
            .into_iter()
            .map(|(cand, canon)| (text::edit_distance(&tl, &cand), cand.len(), canon))
            .filter(|(d, _, _)| *d <= max_dist)
            .min_by_key(|(d, len, _)| (*d, *len))
            .map(|(_, _, canon)| canon)
    }

    pub fn push_history(&mut self, t: &str) {
        if let Err(e) = self.history.push(t)
            && !self.history_warned
        {
            self.history_warned = true;
            self.toasts.warn(format!("Cannot save prompt history: {e}"));
        }
    }
    // -----------------------------------------------------------------------
    // Autocomplete
    // -----------------------------------------------------------------------

    pub fn update_autocomplete(&mut self) {
        self.update_autocomplete_inner(false);
    }

    /// Recomputes autocomplete after a user text edit, clearing any prior manual popup selection.
    pub fn update_autocomplete_on_edit(&mut self) {
        self.shell_tab_requested = false;
        self.shell_complete_errors.clear();
        if let Some(ac) = self.ac.as_mut() {
            ac.explicitly_selected = false;
            ac.sel = 0;
            ac.scroll = 0;
        }
        self.update_autocomplete_inner(false);
    }
    /// Explicit `Tab` press when `self.ac` is currently `None` (e.g. empty `!` shell prompt).
    pub fn trigger_tab_completion(&mut self) -> bool {
        self.suppress_ac = false;
        if self.active_shell_mode() {
            self.shell_tab_requested = true;
        }
        self.update_autocomplete_inner(true);
        self.ac.is_some()
    }

    fn update_autocomplete_inner(&mut self, explicit_tab: bool) {
        if self.readonly {
            self.files_due = None;
            self.shell_complete_due = None;
            self.ac = None;
            return;
        }
        if self.suppress_ac {
            self.ac = None;
            self.shell_tab_requested = false;
            self.shell_complete_due = None;
            return;
        }
        if self.mode == Mode::Watch && self.watch.focus.is_none() {
            self.files_due = None;
            self.shell_complete_due = None;
            self.ac = None;
            return;
        }
        if self.active_shell_mode() {
            self.files_due = None;
            self.update_shell_autocomplete(explicit_tab);
            return;
        }
        self.shell_complete_due = None;
        let (before, mention, at0_bound, slash_tok) = {
            let Some(ed) = self.active_editor() else {
                self.files_due = None;
                self.ac = None;
                return;
            };
            let cursor = ed.cursor.min(ed.text.len());
            let before = ed.text[..cursor].to_string();
            let mention = ed.mention();
            let at0_bound = ed.commands.iter().any(|c| c.start == 0);
            let slash_tok = slash_token_at(&ed.text, cursor).and_then(|(start, end, q)| {
                let already_bound = ed.commands.iter().any(|c| c.start < end && c.end > start);
                if already_bound {
                    None
                } else {
                    let include_builtin = ed.text[..start].trim().is_empty();
                    Some((start, q.to_string(), include_builtin))
                }
            });
            (before, mention, at0_bound, slash_tok)
        };
        if before.starts_with('/')
            && !before.contains('\n')
            && before[1..].contains(char::is_whitespace)
            && !at0_bound
            && self.update_slash_arg_autocomplete(&before)
        {
            self.files_due = None;
            return;
        }
        if let Some((token_start, q, include_builtin)) = slash_tok {
            let items = self.slash_completions(&q, include_builtin);
            let prev = self.ac.take();
            self.ac = Autocomplete::new(
                AcKind::Slash,
                " commands ",
                items,
                token_start,
                false,
                prev.as_ref(),
            );
            self.files_due = None;
            return;
        }
        if let Some((_, q)) = mention {
            if self.ac.as_ref().is_some_and(|a| a.kind != AcKind::File) {
                self.ac = None;
            }
            self.files_due = Some((Instant::now() + FILE_QUERY_DEBOUNCE, q));
            return;
        }
        self.files_due = None;
        self.ac = None;
    }

    fn update_slash_arg_autocomplete(&mut self, before: &str) -> bool {
        let rest = &before[1..];
        let Some(ws_idx) = rest.find(char::is_whitespace) else {
            return false;
        };
        let cmd_tok = &rest[..ws_idx];
        let Some(cmd_def) = find_cmd(cmd_tok) else {
            // Custom command: return false so `@<file>` mentions in custom command args work!
            return false;
        };
        let after_cmd_byte = 1 + ws_idx;
        let ws_len: usize = before[after_cmd_byte..]
            .chars()
            .take_while(|c| c.is_whitespace())
            .map(char::len_utf8)
            .sum();
        let arg_start = after_cmd_byte + ws_len;
        let arg_raw = &before[arg_start..];
        match cmd_def.name {
            cmd::CD => {
                let items = self.path_completion_items(arg_raw, false, false, false, None);
                let prev = self.ac.take();
                self.ac = Autocomplete::new(
                    AcKind::SlashArg,
                    " directories ",
                    items,
                    arg_start,
                    true,
                    prev.as_ref(),
                );
                true
            }
            cmd::EXPORT => {
                let default_file = self
                    .active_target_session()
                    .as_ref()
                    .map(|sid| format!("ref-session-{sid}.md"));
                let items = self.path_completion_items(
                    arg_raw,
                    true,
                    false,
                    false,
                    default_file.as_deref(),
                );
                let prev = self.ac.take();
                self.ac = Autocomplete::new(
                    AcKind::SlashArg,
                    " export path ",
                    items,
                    arg_start,
                    true,
                    prev.as_ref(),
                );
                true
            }
            cmd::VARIANT => {
                let items = self.variant_arg_completions(arg_raw);
                let prev = self.ac.take();
                self.ac = Autocomplete::new(
                    AcKind::SlashArg,
                    " variants ",
                    items,
                    arg_start,
                    false,
                    prev.as_ref(),
                );
                true
            }
            cmd::MODELS => {
                let items = self.model_arg_completions(arg_raw);
                let prev = self.ac.take();
                self.ac = Autocomplete::new(
                    AcKind::SlashArg,
                    " models ",
                    items,
                    arg_start,
                    false,
                    prev.as_ref(),
                );
                true
            }
            cmd::AGENTS => {
                let items = self.agent_arg_completions(arg_raw);
                let prev = self.ac.take();
                self.ac = Autocomplete::new(
                    AcKind::SlashArg,
                    " agents ",
                    items,
                    arg_start,
                    false,
                    prev.as_ref(),
                );
                true
            }
            cmd::SESSIONS | cmd::PIN => {
                self.ensure_history_loaded();
                let items = self.session_arg_completions(arg_raw);
                let prev = self.ac.take();
                self.ac = Autocomplete::new(
                    AcKind::SlashArg,
                    " sessions ",
                    items,
                    arg_start,
                    false,
                    prev.as_ref(),
                );
                true
            }
            cmd::CLOSE_SESSION => {
                let (tok_start, tok_raw) = last_arg_token(before, arg_start);
                let prior = text::split_shell_words(&before[arg_start..tok_start]);
                let items = self.close_session_arg_completions(&tok_raw, &prior);
                let freeform = !prior.is_empty() && tok_raw.is_empty();
                let prev = self.ac.take();
                self.ac = Autocomplete::new(
                    AcKind::SlashArg,
                    " live sessions ",
                    items,
                    tok_start,
                    freeform,
                    prev.as_ref(),
                );
                true
            }
            cmd::MCP => {
                if !self.mcp_loaded {
                    self.refresh_mcp();
                }
                let items = self.mcp_arg_completions(arg_raw);
                let prev = self.ac.take();
                self.ac = Autocomplete::new(
                    AcKind::SlashArg,
                    " mcp servers ",
                    items,
                    arg_start,
                    false,
                    prev.as_ref(),
                );
                true
            }
            cmd::UPDATE => {
                if let Some(ws2) = arg_raw.find(char::is_whitespace) {
                    let sub = &arg_raw[..ws2];
                    if !sub.eq_ignore_ascii_case("notes") && !sub.eq_ignore_ascii_case("apply") {
                        self.ac = None;
                        return true;
                    }
                    let after_sub = arg_start + ws2;
                    let ws2_len: usize = before[after_sub..]
                        .chars()
                        .take_while(|c| c.is_whitespace())
                        .map(char::len_utf8)
                        .sum();
                    let tag_start = after_sub + ws2_len;
                    let tag_raw = &before[tag_start..];
                    if tag_raw.contains(char::is_whitespace) {
                        self.ac = None;
                        return true;
                    }
                    self.ensure_releases_cached();
                    let items = self.update_release_tag_completions(tag_raw);
                    let prev = self.ac.take();
                    self.ac = Autocomplete::new(
                        AcKind::SlashArg,
                        " releases ",
                        items,
                        tag_start,
                        true,
                        prev.as_ref(),
                    );
                    true
                } else {
                    let items = Self::update_subcommand_completions(arg_raw);
                    let prev = self.ac.take();
                    self.ac = Autocomplete::new(
                        AcKind::SlashArg,
                        UPDATE_AC_TITLE,
                        items,
                        arg_start,
                        false,
                        prev.as_ref(),
                    );
                    true
                }
            }
            cmd::GOAL => {
                if let Some(ws2) = arg_raw.find(char::is_whitespace) {
                    let sub = arg_raw[..ws2].to_ascii_lowercase();
                    let after_sub = arg_start + ws2;
                    let ws2_len: usize = before[after_sub..]
                        .chars()
                        .take_while(|c| c.is_whitespace())
                        .map(char::len_utf8)
                        .sum();
                    let sub_arg_start = after_sub + ws2_len;
                    match sub.as_str() {
                        "add" | "files" => {
                            let (tok_start, tok_raw) = last_arg_token(before, sub_arg_start);
                            let items =
                                self.path_completion_items(&tok_raw, true, true, true, None);
                            let prev = self.ac.take();
                            self.ac = Autocomplete::new(
                                AcKind::SlashArg,
                                GOAL_FILES_AC_TITLE,
                                items,
                                tok_start,
                                true,
                                prev.as_ref(),
                            );
                        }
                        "remove" | "rm" => {
                            let (tok_start, tok_raw) = last_arg_token(before, sub_arg_start);
                            let prior = text::split_shell_words(&before[sub_arg_start..tok_start]);
                            let items = self.goal_remove_arg_completions(&tok_raw, &prior);
                            let prev = self.ac.take();
                            self.ac = Autocomplete::new(
                                AcKind::SlashArg,
                                GOAL_REMOVE_AC_TITLE,
                                items,
                                tok_start,
                                true,
                                prev.as_ref(),
                            );
                        }
                        "clear" => {
                            let sub_arg_raw = &before[sub_arg_start..];
                            if sub_arg_raw.contains(char::is_whitespace) {
                                self.ac = None;
                            } else {
                                let items = Self::goal_clear_arg_completions(sub_arg_raw);
                                let prev = self.ac.take();
                                self.ac = Autocomplete::new(
                                    AcKind::SlashArg,
                                    GOAL_CLEAR_AC_TITLE,
                                    items,
                                    sub_arg_start,
                                    false,
                                    prev.as_ref(),
                                );
                            }
                        }
                        _ => self.ac = None,
                    }
                } else {
                    let items = Self::goal_subcommand_completions(arg_raw);
                    let prev = self.ac.take();
                    self.ac = Autocomplete::new(
                        AcKind::SlashArg,
                        GOAL_AC_TITLE,
                        items,
                        arg_start,
                        false,
                        prev.as_ref(),
                    );
                }
                true
            }
            _ => false,
        }
    }

    fn update_shell_autocomplete(&mut self, explicit_tab: bool) {
        let show_empty = explicit_tab || self.shell_tab_requested;
        let Some(ed) = self.active_editor() else {
            if show_empty {
                let items = self.shell_cmd_completions("", true);
                self.set_ac(AcKind::ShellCmd, " shell ", items, 0, true);
            } else {
                self.ac = None;
            }
            self.shell_complete_due = None;
            return;
        };
        let cursor = ed.cursor.min(ed.text.len());
        let before = ed.text[..cursor].to_string();
        match shell_token_context(&before) {
            ShellTokenPos::Command {
                start,
                raw,
                at_line_start,
            } => {
                self.shell_complete_due = None;
                if raw.is_empty() && !show_empty {
                    self.ac = None;
                    return;
                }
                let is_path_cmd = raw.contains('/')
                    || (cfg!(windows) && raw.contains('\\'))
                    || raw.starts_with('.')
                    || raw.starts_with('~')
                    || has_drive_prefix(&raw);
                if is_path_cmd {
                    self.show_shell_path_ac(start, &raw, true);
                    return;
                }
                let items = self.shell_cmd_completions(&raw, at_line_start);
                self.set_ac(AcKind::ShellCmd, " shell ", items, start, true);
            }
            ShellTokenPos::Arg { start, raw } => {
                self.update_shell_arg_autocomplete(&before, start, &raw, show_empty, explicit_tab);
            }
        }
    }

    fn set_ac(
        &mut self,
        kind: AcKind,
        title: &str,
        items: Vec<(String, String, String)>,
        start: usize,
        freeform_enter: bool,
    ) {
        let prev = self.ac.take();
        self.ac = Autocomplete::new(kind, title, items, start, freeform_enter, prev.as_ref());
    }

    fn show_shell_path_ac(&mut self, start: usize, raw: &str, show_empty: bool) {
        if raw.is_empty() && !show_empty {
            self.ac = None;
            return;
        }
        let items = self.path_completion_items(raw, true, true, true, None);
        self.set_ac(AcKind::ShellPath, " files ", items, start, true);
    }

    fn update_shell_arg_autocomplete(
        &mut self,
        before: &str,
        start: usize,
        raw: &str,
        show_empty: bool,
        explicit_tab: bool,
    ) {
        let raw_unquoted = raw.trim_start_matches(['"', '\'']);
        let is_flag = raw_unquoted.starts_with('-');
        let is_path = !is_flag
            && (raw.contains('/')
                || (cfg!(windows) && raw.contains('\\'))
                || raw_unquoted.starts_with('.')
                || raw_unquoted.starts_with('~')
                || has_drive_prefix(raw_unquoted));
        if is_path {
            self.shell_complete_due = None;
            self.show_shell_path_ac(start, raw, show_empty);
            return;
        }
        let cwd = self.session_cwd();
        let key = ShellCompleteKey {
            cwd: cwd.clone(),
            line: before.to_string(),
        };
        if let Some(cached) = self.shell_complete_cache.get(&key).map(|s| s.to_vec()) {
            self.shell_complete_due = None;
            if !cached.is_empty() {
                let items = build_shell_arg_items(&cached, raw, false, MAX_COMPLETIONS);
                self.set_ac(AcKind::ShellArg, " shell ", items, start, true);
                return;
            }
            if is_flag {
                self.ac = None;
            } else {
                self.show_shell_path_ac(start, raw, show_empty);
            }
            return;
        }
        let err_key = (cwd.clone(), before.to_string());
        let can_query =
            self.connected && (explicit_tab || !self.shell_complete_errors.contains(&err_key));
        if !can_query {
            self.shell_complete_due = None;
        } else if explicit_tab {
            self.shell_complete_due = None;
            self.shell_complete_errors.remove(&err_key);
            self.request_shell_complete(cwd.clone(), before.to_string());
        } else {
            self.shell_complete_due = Some((
                Instant::now() + SHELL_COMPLETE_DEBOUNCE,
                cwd.clone(),
                before.to_string(),
            ));
        }
        if let Some(prefix_items) = self
            .shell_complete_cache
            .longest_prefix(&cwd, before, start)
            .map(|s| s.to_vec())
        {
            let items = build_shell_arg_items(&prefix_items, raw, true, MAX_COMPLETIONS);
            if !items.is_empty() {
                self.set_ac(AcKind::ShellArg, " shell ", items, start, true);
                return;
            }
        }
        if is_flag {
            self.ac = None;
        } else {
            self.show_shell_path_ac(start, raw, show_empty);
        }
    }

    fn path_completion_items(
        &mut self,
        raw: &str,
        include_files: bool,
        shell_escape: bool,
        trailing_space_on_file: bool,
        extra_file: Option<&str>,
    ) -> Vec<(String, String, String)> {
        let sp = split_dir_query(raw);
        let key = DirKey {
            cwd: self.session_cwd(),
            path: sp.req_dir.clone(),
            include_files,
        };
        let mut out = Vec::new();
        if let Some(def) = extra_file
            && sp.display_prefix.is_empty()
            && (sp.name_prefix.is_empty()
                || def
                    .to_lowercase()
                    .starts_with(&sp.name_prefix.to_lowercase()))
        {
            out.push((def.to_string(), def.to_string(), "default filename".into()));
        }
        if let Some(listing) = self.dir_cache.get(&key).cloned() {
            out.extend(build_dir_items(
                &listing,
                &sp,
                include_files,
                shell_escape,
                trailing_space_on_file,
            ));
        } else {
            self.request_dirs(key);
        }
        out
    }

    fn shell_cmd_completions(
        &mut self,
        query: &str,
        include_history: bool,
    ) -> Vec<(String, String, String)> {
        let ql = query.trim().to_lowercase();
        let mut out: Vec<(String, String, String)> = Vec::new();
        let mut seen = HashSet::new();
        if include_history && !ql.is_empty() {
            for h in self.history.items.iter().rev() {
                if let Some(cmd) = h.strip_prefix('!').map(str::trim)
                    && !cmd.is_empty()
                    && cmd.to_lowercase().starts_with(&ql)
                    && seen.insert(cmd.to_string())
                {
                    out.push((cmd.to_string(), format!("!{cmd}"), "history".into()));
                    if out.len() >= SHELL_HISTORY_MAX {
                        break;
                    }
                }
            }
        }
        if let Some(bins) = self.bin_cache.get(&ql).cloned() {
            for b in bins {
                let ins = format!("{b} ");
                if seen.insert(b.clone()) {
                    out.push((ins, b, String::new()));
                }
            }
        } else {
            self.request_binaries(ql.clone());
            // Serve matching entries from the longest cached prefix while `ql` is in flight (0-flicker).
            if let Some((_, cached)) = self
                .bin_cache
                .iter()
                .filter(|(k, _)| ql.starts_with(k.as_str()))
                .max_by_key(|(k, _)| k.len())
            {
                for b in cached {
                    if text::fuzzy_score(b, &ql).is_some() && seen.insert(b.clone()) {
                        out.push((format!("{b} "), b.clone(), String::new()));
                    }
                }
            }
        }
        out.truncate(MAX_COMPLETIONS);
        out
    }

    fn variant_arg_completions(&self, q: &str) -> Vec<(String, String, String)> {
        let q = q.trim();
        let cur_model = self
            .active_target_session()
            .and_then(|id| self.views.get(&id))
            .map(|v| v.info.model.clone())
            .or_else(|| self.effective_draft_model());
        let variants = cur_model
            .as_ref()
            .and_then(|m| find_model(self.models(), m))
            .map(|m| m.variants.as_slice())
            .unwrap_or(&[]);
        let mut scored = Vec::new();
        if let Some(s) = text::fuzzy_score("default", q) {
            scored.push((
                s + 5,
                (
                    "default".to_string(),
                    "default".to_string(),
                    "model default".to_string(),
                ),
            ));
        }
        for v in variants {
            if let Some(s) = text::fuzzy_score(v, q) {
                scored.push((s + 10, (v.clone(), v.clone(), String::new())));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored.into_iter().map(|x| x.1).collect()
    }

    fn model_arg_completions(&self, q: &str) -> Vec<(String, String, String)> {
        let q = q.trim();
        let mut scored = Vec::new();
        for m in self.models() {
            let key = format!("{}/{}", m.provider, m.id);
            let hay = format!("{} {} {} {}", key, m.name, m.id, m.provider_name);
            let s_id = text::fuzzy_score(&m.id, q).map(|s| s + 20);
            let s_key = text::fuzzy_score(&key, q).map(|s| s + 15);
            let s_all = text::fuzzy_score(&hay, q);
            if let Some(score) = s_id.max(s_key).max(s_all) {
                let provider = if m.provider_name.is_empty() {
                    &m.provider
                } else {
                    &m.provider_name
                };
                scored.push((
                    score,
                    (key.clone(), key, format!("{} · {}", m.name, provider)),
                ));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored
            .into_iter()
            .map(|x| x.1)
            .take(MAX_COMPLETIONS)
            .collect()
    }

    fn agent_arg_completions(&self, q: &str) -> Vec<(String, String, String)> {
        let q = q.trim();
        let mut scored = Vec::new();
        for a in self.agents() {
            if let Some(score) = text::fuzzy_score(&a.name, q) {
                scored.push((
                    score,
                    (
                        a.name.clone(),
                        a.name.clone(),
                        text::one_line(&a.description),
                    ),
                ));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored.into_iter().map(|x| x.1).collect()
    }

    fn session_arg_completions(&self, q: &str) -> Vec<(String, String, String)> {
        let q = q.trim().trim_matches(|c| c == '"' || c == '\'');
        let mut all: Vec<(&SessionInfo, bool)> = self
            .live
            .iter()
            .filter(|s| s.live)
            .map(|s| (s, true))
            .collect();
        let live_ids: HashSet<&str> = all.iter().map(|(s, _)| s.id.as_str()).collect();
        for h in &self.history_list {
            if !live_ids.contains(h.id.as_str()) {
                all.push((h, false));
            }
        }
        let mut name_counts: HashMap<&str, usize> = HashMap::new();
        for (s, _) in &all {
            if !s.name.is_empty() {
                *name_counts.entry(s.name.as_str()).or_default() += 1;
            }
        }
        let mut scored = Vec::new();
        for (s, is_live) in all {
            let label = crate::util::session_label(s);
            let val_raw = if !s.name.is_empty() && name_counts.get(s.name.as_str()) == Some(&1) {
                &s.name
            } else {
                &s.id
            };
            let val = if val_raw.contains(char::is_whitespace) {
                format!("\"{val_raw}\"")
            } else {
                val_raw.clone()
            };
            let hay = format!("{} {} {}", s.name, s.id, s.title);
            let s_name = text::fuzzy_score(&label, q).map(|sc| sc + 20);
            let s_all = text::fuzzy_score(&hay, q);
            if let Some(score) = s_name.max(s_all) {
                let kind = if is_live { "live" } else { "history" };
                scored.push((
                    score + if is_live { 15 } else { 0 },
                    (val, label, kind.into()),
                ));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored
            .into_iter()
            .map(|x| x.1)
            .take(MAX_COMPLETIONS)
            .collect()
    }

    fn close_session_arg_completions(
        &self,
        q: &str,
        already: &[String],
    ) -> Vec<(String, String, String)> {
        let q = q.trim().trim_matches(|c| c == '"' || c == '\'');
        let mut scored = Vec::new();
        for s in self.live.iter().filter(|s| s.live) {
            let taken = already.iter().any(|a| {
                a.eq_ignore_ascii_case(&s.id)
                    || (!s.name.is_empty() && a.eq_ignore_ascii_case(&s.name))
            });
            if taken {
                continue;
            }
            let label = crate::util::session_label(s);
            let tok_raw = if s.name.is_empty() { &s.id } else { &s.name };
            let tok = if tok_raw.contains(char::is_whitespace) {
                format!("\"{tok_raw}\" ")
            } else {
                format!("{tok_raw} ")
            };
            let hay = format!("{} {} {}", s.name, s.id, s.title);
            let s_name = text::fuzzy_score(&label, q).map(|sc| sc + 20);
            let s_all = text::fuzzy_score(&hay, q);
            if let Some(score) = s_name.max(s_all) {
                scored.push((score, (tok, label, s.agent.clone())));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored
            .into_iter()
            .map(|x| x.1)
            .take(MAX_COMPLETIONS)
            .collect()
    }

    fn mcp_arg_completions(&self, q: &str) -> Vec<(String, String, String)> {
        let q = q.trim();
        let mut scored = Vec::new();
        if !self.mcp.is_empty() {
            for e in &self.mcp {
                if let Some(score) = text::fuzzy_score(&e.name, q) {
                    scored.push((
                        score,
                        (
                            e.name.clone(),
                            e.name.clone(),
                            crate::ui::mcp::status_text(e).0,
                        ),
                    ));
                }
            }
        } else if let Some(cfg) = &self.config {
            for (name, line) in &cfg.mcp {
                if let Some(score) = text::fuzzy_score(name, q) {
                    scored.push((score, (name.clone(), name.clone(), line.clone())));
                }
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored.into_iter().map(|x| x.1).collect()
    }

    fn update_subcommand_completions(q: &str) -> Vec<(String, String, String)> {
        const SUBCOMMANDS: &[(&str, &str, &str)] = &[
            ("check", "check", "Check for updates now"),
            (
                "notes ",
                "notes",
                "Browse historical release notes (optional tag)",
            ),
            (
                "apply ",
                "apply",
                "Download and install update (optional tag)",
            ),
        ];
        let q = q.trim();
        let mut scored = Vec::new();
        for &(insert, label, desc) in SUBCOMMANDS {
            if let Some(score) = text::fuzzy_score(label, q) {
                scored.push((
                    score,
                    (insert.to_string(), label.to_string(), desc.to_string()),
                ));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored.into_iter().map(|x| x.1).collect()
    }

    fn goal_subcommand_completions(q: &str) -> Vec<(String, String, String)> {
        const SUBCOMMANDS: &[(&str, &str, &str)] = &[
            ("text ", "text", "Set inline goal text"),
            ("add ", "add", "Append goal file(s)"),
            ("files ", "files", "Replace bound goal file(s)"),
            ("remove ", "remove", "Remove bound goal file(s)"),
            ("clear ", "clear", "Clear goal, text, or files"),
        ];
        let q = q.trim();
        let mut scored = Vec::new();
        for &(insert, label, desc) in SUBCOMMANDS {
            if let Some(score) = text::fuzzy_score(label, q) {
                scored.push((
                    score,
                    (insert.to_string(), label.to_string(), desc.to_string()),
                ));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored.into_iter().map(|x| x.1).collect()
    }

    fn goal_clear_arg_completions(q: &str) -> Vec<(String, String, String)> {
        const OPTIONS: &[(&str, &str)] = &[
            ("text", "Clear inline goal text only"),
            ("files", "Clear bound goal files only"),
        ];
        let q = q.trim();
        let mut scored = Vec::new();
        for &(label, desc) in OPTIONS {
            if let Some(score) = text::fuzzy_score(label, q) {
                scored.push((
                    score,
                    (label.to_string(), label.to_string(), desc.to_string()),
                ));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored.into_iter().map(|x| x.1).collect()
    }

    fn goal_remove_arg_completions(
        &self,
        q: &str,
        prior: &[String],
    ) -> Vec<(String, String, String)> {
        let sid = self.active_target_session();
        let Some(goal) = self.current_goal_for(sid.as_deref()) else {
            return Vec::new();
        };
        let q = q.trim().trim_start_matches(['"', '\'']);
        let mut scored = Vec::new();
        for path in goal.files {
            if prior.iter().any(|p| p == &path) {
                continue;
            }
            if let Some(score) = text::fuzzy_score(&path, q) {
                let insert = if path.contains(char::is_whitespace) {
                    format!("\"{path}\" ")
                } else {
                    format!("{path} ")
                };
                let label = std::path::Path::new(&path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&path)
                    .to_string();
                let desc = text::tilde(&path);
                scored.push((score, (insert, label, desc)));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored.into_iter().map(|x| x.1).collect()
    }

    fn update_release_tag_completions(&self, q: &str) -> Vec<(String, String, String)> {
        let q = q.trim();
        let now_ms = ref_proto::now_ms();
        let mut scored = Vec::new();
        for rel in &self.releases_cache {
            let s_tag = text::fuzzy_score(&rel.tag, q).map(|s| s + 20);
            let s_name = text::fuzzy_score(&rel.name, q);
            if let Some(score) = s_tag.max(s_name) {
                let mut meta = Vec::new();
                let date = format_release_relative_at(&rel.published_at, now_ms);
                if !date.is_empty() {
                    meta.push(date);
                }
                meta.push(if rel.prerelease {
                    "[pre-release]".to_string()
                } else {
                    "[stable]".to_string()
                });
                if rel.is_current {
                    meta.push("[current]".to_string());
                }
                scored.push((score, (rel.tag.clone(), rel.tag.clone(), meta.join(" · "))));
            }
        }
        scored.sort_by_key(|x| std::cmp::Reverse(x.0));
        scored
            .into_iter()
            .map(|x| x.1)
            .take(MAX_COMPLETIONS)
            .collect()
    }

    fn ensure_history_loaded(&mut self) {
        if self.readonly {
            return;
        }
        if self.history_loaded || self.history_inflight || !self.connected {
            return;
        }
        self.history_inflight = true;
        self.req(
            Request::ListHistory {
                cwd: None,
                limit: Some(HISTORY_LIST_LIMIT),
                offset: None,
                exclude_live: None,
                creator: None,
                query: None,
            },
            Pending::HistoryBg,
        );
    }

    fn is_session_query_known_or_inflight(&self, q: &str) -> bool {
        if q.is_empty() {
            return true;
        }
        self.live
            .iter()
            .any(|s| s.live && (s.id == q || s.name == q))
            || self.history_list.iter().any(|s| s.id == q || s.name == q)
            || self.resolved_sessions.contains_key(q)
            || self.resolving_sessions.contains(q)
    }

    fn collect_unresolved_session_queries<'a>(
        &self,
        msgs: impl IntoIterator<Item = &'a Message>,
    ) -> Vec<String> {
        let mut queries = Vec::new();
        let mut seen = HashSet::new();
        for m in msgs {
            for q in crate::ui::message::message_session_queries(m) {
                if seen.insert(q.clone()) && !self.is_session_query_known_or_inflight(&q) {
                    queries.push(q);
                }
            }
        }
        queries
    }

    fn send_resolve_sessions(&mut self, queries: Vec<String>) {
        if self.readonly
            || queries.is_empty()
            || !self.connected
            || self.resolve_sessions_unsupported
        {
            return;
        }
        let generation = self.resolve_sessions_gen;
        for chunk in queries.chunks(RESOLVE_SESSIONS_BATCH_SIZE) {
            let batch = chunk.to_vec();
            for q in &batch {
                self.resolving_sessions.insert(q.clone());
            }
            if !self.req(
                Request::ResolveSessions {
                    queries: batch.clone(),
                },
                Pending::ResolveSessions {
                    queries: batch.clone(),
                    generation,
                },
            ) {
                for q in &batch {
                    self.resolving_sessions.remove(q);
                }
            }
        }
    }

    fn request_resolve_sessions_for(&mut self, msgs: &[Message]) {
        if self.readonly || !self.connected || self.resolve_sessions_unsupported {
            return;
        }
        let queries = self.collect_unresolved_session_queries(msgs.iter());
        self.send_resolve_sessions(queries);
    }

    fn request_resolve_sessions_for_loaded_views(&mut self) {
        if self.readonly || !self.connected || self.resolve_sessions_unsupported {
            return;
        }
        let mut keys: Vec<&str> = self.views.keys().map(String::as_str).collect();
        keys.sort_unstable();
        let queries = self.collect_unresolved_session_queries(
            keys.into_iter()
                .filter_map(|k| self.views.get(k))
                .flat_map(|v| v.messages.iter()),
        );
        self.send_resolve_sessions(queries);
    }

    fn on_resolve_sessions_response(
        &mut self,
        queries: Vec<String>,
        generation: u64,
        result: &Value,
    ) {
        if generation != self.resolve_sessions_gen {
            return;
        }
        for q in &queries {
            self.resolving_sessions.remove(q);
        }
        if let Some(map) = result.get("resolved").and_then(Value::as_object) {
            for (k, v) in map {
                let resolved_id = v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if let Some(id) = &resolved_id {
                    self.resolved_sessions
                        .entry(id.clone())
                        .or_insert_with(|| Some(id.clone()));
                }
                self.resolved_sessions.insert(k.clone(), resolved_id);
            }
        }
        for q in queries {
            self.resolved_sessions.entry(q).or_insert(None);
        }
    }

    fn invalidate_resolved_sessions(&mut self) {
        self.resolved_sessions.clear();
        self.resolving_sessions.clear();
        self.resolve_sessions_gen = self.resolve_sessions_gen.wrapping_add(1);
    }

    fn request_dirs(&mut self, key: DirKey) {
        if !self.connected {
            return;
        }
        let inflight_key = (key.cwd.clone(), key.path.clone(), key.include_files);
        if !self.dirs_inflight.insert(inflight_key) {
            return;
        }
        self.req(
            Request::ListDirs {
                path: key.path.clone(),
                cwd: (!key.cwd.is_empty()).then(|| key.cwd.clone()),
                include_files: key.include_files,
            },
            Pending::Dirs { key },
        );
    }

    fn request_binaries(&mut self, query: String) {
        if !self.connected || !self.bins_inflight.insert(query.clone()) {
            return;
        }
        self.req(
            Request::ListBinaries {
                query: query.clone(),
                limit: Some(MAX_COMPLETIONS),
            },
            Pending::Binaries { query },
        );
    }

    fn request_shell_complete(&mut self, cwd: String, line: String) {
        let inflight_key = (cwd.clone(), line.clone());
        if !self.connected || !self.shell_complete_inflight.insert(inflight_key) {
            return;
        }
        let cursor = Some(line.len());
        self.req(
            Request::CompleteShell {
                cwd: cwd.clone(),
                line: line.clone(),
                cursor,
                limit: Some(MAX_COMPLETIONS),
            },
            Pending::ShellComplete { cwd, line },
        );
    }

    /// Slash commands (built-in and from the backend config) matching `q`, best match first.
    fn slash_completions(&self, q: &str, include_builtin: bool) -> Vec<(String, String, String)> {
        let mut items: Vec<(i64, (String, String, String))> = Vec::new();
        if include_builtin {
            for c in COMMANDS {
                if let Some((score, label)) = best_command_match(c, q) {
                    let value = if c.requires_args {
                        format!("/{} ", c.name)
                    } else {
                        format!("/{}", c.name)
                    };
                    items.push((
                        score + CANONICAL_NAME_SCORE_BONUS,
                        (value, label, c.desc.to_string()),
                    ));
                }
            }
        }
        if let Some(cfg) = &self.config {
            for c in &cfg.commands {
                if let Some(s) = text::fuzzy_score(&c.name, q) {
                    items.push((
                        s,
                        (
                            format!("/{}", c.name),
                            format!("/{}", c.name),
                            c.description.clone(),
                        ),
                    ));
                }
            }
        }
        items.sort_by_key(|x| std::cmp::Reverse(x.0));
        items
            .into_iter()
            .map(|x| x.1)
            .take(MAX_COMPLETIONS)
            .collect()
    }

    fn request_files(&mut self, q: String) {
        if self.files_inflight {
            self.files_want = Some(q);
            return;
        }
        self.files_inflight = true;
        self.req(
            Request::ListFiles {
                cwd: self.session_cwd(),
                query: q.clone(),
                limit: Some(FILE_QUERY_LIMIT),
            },
            Pending::Files { query: q },
        );
    }

    fn submit_active_slash(&mut self) {
        match self.mode {
            Mode::Chat => self.submit(),
            Mode::Watch => {
                if let Some(tile) = self.watch.focus.clone() {
                    self.submit_tile_command(&tile);
                }
            }
        }
    }

    /// Accepts the selected completion (`run`: pressed Enter or clicked, `false`: pressed Tab).
    /// Returns true if the command was executed directly.
    pub fn accept_completion(&mut self, run: bool) -> bool {
        let Some(ac) = self.ac.take() else {
            return false;
        };
        self.shell_tab_requested = false;
        let Some((value, _, _)) = ac.items.get(ac.sel).cloned() else {
            return false;
        };
        match ac.kind {
            AcKind::Slash => {
                let name = value.trim().trim_start_matches('/').to_string();
                let (start, end, has_surrounding, typed_raw) = {
                    let Some(ed) = self.active_editor() else {
                        return false;
                    };
                    let start = ac.start.min(ed.text.len());
                    let cursor = ed.cursor.min(ed.text.len()).max(start);
                    let end = ed.text[cursor..]
                        .find(char::is_whitespace)
                        .map(|i| cursor + i)
                        .unwrap_or(ed.text.len());
                    let has_surrounding =
                        !ed.text[..start].trim().is_empty() || !ed.text[end..].trim().is_empty();
                    let typed_raw = ed.text[start..end]
                        .trim()
                        .trim_start_matches('/')
                        .to_string();
                    (start, end, has_surrounding, typed_raw)
                };
                if let Some(builtin) = find_cmd(&name) {
                    if has_surrounding {
                        if let Some(ed) = self.active_editor_mut() {
                            ed.replace_range(start, end, &value);
                        }
                        return false;
                    }
                    let requires_args = builtin.requires_args;
                    let typed_canon = find_cmd(&typed_raw)
                        .map(|c| c.name.to_string())
                        .unwrap_or(typed_raw);
                    let exact = typed_canon.eq_ignore_ascii_case(&name);
                    if run && (!requires_args || exact) {
                        if let Some(ed) = self.active_editor_mut() {
                            ed.set_text(&format!("/{name}"));
                        }
                        self.submit_active_slash();
                        return true;
                    }
                    if let Some(ed) = self.active_editor_mut() {
                        ed.set_text(&value);
                    }
                    return false;
                }
                let canon_name = find_custom_cmd(self.config.as_ref(), &name)
                    .map(|c| c.name.clone())
                    .unwrap_or(name);
                if let Some(ed) = self.active_editor_mut() {
                    ed.insert_command_token(start, end, &canon_name);
                }
                if run && !has_surrounding {
                    self.submit_active_slash();
                    return true;
                }
            }
            AcKind::SlashArg => {
                let at_end = if let Some(ed) = self.active_editor_mut() {
                    ed.replace_before_cursor(ac.start, &value);
                    ed.cursor == ed.text.len()
                } else {
                    false
                };
                // `/update apply` takes an optional tag and triggers a self-update; completing
                // `apply` on Enter should open level-2 tag completions rather than firing
                // `ApplyUpdate` immediately.
                let defer_submit = (ac.title == UPDATE_AC_TITLE
                    && value.trim().eq_ignore_ascii_case("apply"))
                    || ac.title == GOAL_AC_TITLE
                    || (ac.title == GOAL_FILES_AC_TITLE
                        && (value.ends_with('/') || value.ends_with('\\')));
                if run && at_end && !defer_submit {
                    self.submit_active_slash();
                    return true;
                }
            }
            AcKind::File | AcKind::ShellCmd | AcKind::ShellPath | AcKind::ShellArg => {
                if let Some(ed) = self.active_editor_mut() {
                    ed.replace_before_cursor(ac.start, &value);
                }
            }
        }
        false
    }
    // -----------------------------------------------------------------------
    // Housekeeping
    // -----------------------------------------------------------------------

    fn shown_session_ids(&self) -> Vec<String> {
        match self.mode {
            Mode::Chat => self.current.iter().cloned().collect(),
            Mode::Watch => {
                if let Some(z) = &self.watch.zoom {
                    vec![z.clone()]
                } else {
                    self.watch.tiles.iter().map(|(s, _)| s.clone()).collect()
                }
            }
        }
    }

    /// Schedules an 80ms debounced `Request::Messages` page fetch when near the top or bottom of the loaded window.
    pub fn schedule_history_window(&mut self) {
        let now = Instant::now();
        for sid in self.shown_session_ids() {
            let Some(v) = self.views.get_mut(&sid) else {
                continue;
            };
            let Some((start, end, _)) = v.desired_page_range() else {
                v.range_due = None;
                continue;
            };
            let keep_deadline = v.range_due.is_some_and(|(_, s, e)| s == start && e == end);
            if !keep_deadline {
                v.range_due = Some((now + RANGE_DEBOUNCE, start, end));
            }
        }
    }

    fn send_page_range(&mut self, sid: String, start: usize, end: usize, is_older: bool) {
        let Some((generation, limit, before)) = self.views.get_mut(&sid).map(|v| {
            v.range_due = None;
            let before = if is_older {
                v.messages.first().map(|m| m.id.clone())
            } else {
                None
            };
            (v.history_gen, v.page_size() as u32, before)
        }) else {
            return;
        };
        let (req_start, req_end) = if before.is_some() {
            (None, None)
        } else {
            (Some(start as u64), Some(end as u64))
        };
        let kind = if is_older {
            RangeKind::Prepend
        } else {
            RangeKind::Append
        };
        if self.req(
            Request::Messages {
                session_id: sid.clone(),
                before,
                start_seq: req_start,
                end_seq: req_end,
                limit: Some(limit),
            },
            Pending::MessagesRange {
                sid: sid.clone(),
                generation,
                start_seq: start,
                end_seq: end,
                kind,
            },
        ) && let Some(v) = self.views.get_mut(&sid)
            && v.history_gen == generation
        {
            v.range_pending = Some((generation, start, end));
        }
    }

    /// Requests older/newer page ranges immediately for shown transcripts whose viewport is near the window edge.
    pub fn load_older(&mut self) {
        for sid in self.shown_session_ids() {
            let Some((start, end, is_older)) = self
                .views
                .get(&sid)
                .and_then(SessionView::desired_page_range)
            else {
                continue;
            };
            self.send_page_range(sid, start, end, is_older);
        }
    }

    #[cfg(test)]
    pub fn load_newer(&mut self) {
        for sid in self.shown_session_ids() {
            let Some((start, end, is_older)) = self
                .views
                .get(&sid)
                .and_then(SessionView::desired_page_range)
            else {
                continue;
            };
            if !is_older {
                self.send_page_range(sid, start, end, false);
            }
        }
    }

    /// Whether anything needs periodic redraws, and how often.
    pub fn frame_interval(&self) -> Option<Duration> {
        let scroll_animating = self
            .views
            .values()
            .any(|v| v.chat.scrolling() || v.chat.drag_edge != 0);
        let modal_opening = self.dialog.as_ref().is_some_and(|d| d.animating())
            || self
                .perm
                .as_ref()
                .is_some_and(|p| p.opened.elapsed() < OPEN_SETTLE)
            || self
                .question
                .as_ref()
                .is_some_and(|q| q.opened.elapsed() < OPEN_SETTLE);
        if scroll_animating || self.toasts.animating() || modal_opening {
            return Some(FAST_FRAME);
        }
        if self.deferred.is_some() {
            return Some(DEFERRED_POLL);
        }
        if let Some(at) = self
            .views
            .values()
            .filter_map(|v| v.range_due.map(|(at, _, _)| at))
            .min()
        {
            return Some(
                at.saturating_duration_since(Instant::now())
                    .max(MIN_DEADLINE_WAIT),
            );
        }
        if let Some((at, _)) = &self.files_due {
            return Some(
                at.saturating_duration_since(Instant::now())
                    .max(MIN_DEADLINE_WAIT),
            );
        }
        if let Some((at, _, _)) = &self.shell_complete_due {
            return Some(
                at.saturating_duration_since(Instant::now())
                    .max(MIN_DEADLINE_WAIT),
            );
        }
        if let Some(at) = self.sessions_due {
            return Some(
                at.saturating_duration_since(Instant::now())
                    .max(MIN_DEADLINE_WAIT),
            );
        }
        // Spinners for sessions we don't hold a view of: the sidebar's live list, split tiles that
        // are still loading and the session dialogs all draw from `self.live`.
        let live_list_shown = self.mode == Mode::Watch
            || self.sidebar_shown()
            || matches!(&self.dialog, Some(Dialog::List(d)) if matches!(d.kind, Kind::Sessions | Kind::CloseSessions));
        let any_view_animating = self
            .views
            .values()
            .any(|v| v.animating() || matches!(v.info.status, SessionStatus::Retrying { .. }));
        let live_spinner_shown =
            live_list_shown && self.live.iter().any(|s| s.live && !s.status.is_idle());
        let releases_loading = matches!(&self.dialog, Some(Dialog::List(d)) if d.kind == Kind::Releases)
            && self.releases_browser.as_ref().is_some_and(|b| b.loading);
        let anim = any_view_animating
            || live_spinner_shown
            || releases_loading
            || (!self.connected && self.refused.is_none());
        // Pulsing "connecting" dot of MCP servers (sidebar / dialog).
        let mcp_shown = self.sidebar_shown() || matches!(self.dialog, Some(Dialog::Mcp(_)));
        if anim || (mcp_shown && self.mcp.iter().any(|e| e.connecting())) {
            return Some(TICK);
        }
        if let Some(at) = self.mcp_poll_at {
            return Some(
                at.saturating_duration_since(Instant::now())
                    .max(MIN_DEADLINE_WAIT),
            );
        }
        if let Some(d) = self.toasts.next_deadline() {
            return Some(d.max(FAST_FRAME));
        }
        let key_timer_armed = self.hint.is_some()
            || self.leader.is_some()
            || self.esc_armed.is_some()
            || self.ctrlc_armed.is_some();
        if key_timer_armed {
            return Some(IDLE_TIMER_FRAME);
        }
        None
    }

    /// Whether the chat-mode sidebar is drawn at the current screen size.
    pub fn sidebar_shown(&self) -> bool {
        self.mode == Mode::Chat
            && self.sidebar
            && self.screen.width >= crate::render::SIDEBAR_MIN_SCREEN
            && (self.current.is_some()
                || (self.connected && (!self.live.is_empty() || !self.mcp.is_empty())))
    }

    /// Expires timers (hints, leader, armed keys) and fires debounced range loads.
    pub fn housekeeping(&mut self) {
        if let Some((target_sid, name, args, at)) = self.deferred.take() {
            let target = target_sid.or_else(|| self.active_target_session());
            let session_ok = target
                .as_deref()
                .and_then(|id| self.views.get(id))
                .is_some_and(|v| v.loaded);
            let ready = self.config.is_some() && session_ok;
            if ready {
                self.run_command_for(target, &name, &args);
                self.dirty = true;
            } else if at.elapsed() < DEFERRED_COMMAND_TTL {
                self.deferred = Some((target, name, args, at));
            }
        }
        if self.hint.as_ref().is_some_and(|h| Instant::now() >= h.2) {
            self.hint = None;
            self.dirty = true;
        }
        if self.leader.is_some_and(|l| l.elapsed() > LEADER_TIMEOUT) {
            self.leader = None;
            self.dirty = true;
        }
        if self
            .esc_armed
            .is_some_and(|l| l.elapsed() > ARMED_KEY_TIMEOUT)
        {
            self.esc_armed = None;
        }
        if self
            .ctrlc_armed
            .is_some_and(|l| l.elapsed() > ARMED_KEY_TIMEOUT)
        {
            self.ctrlc_armed = None;
        }
        let now = Instant::now();
        let range_ready = self.shown_session_ids().into_iter().any(|sid| {
            self.views
                .get(&sid)
                .is_some_and(|v| v.range_due.is_some_and(|(at, _, _)| now >= at))
        });
        if range_ready {
            self.load_older();
        }
        if let Some((at, _)) = &self.files_due
            && Instant::now() >= *at
            && let Some((_, q)) = self.files_due.take()
        {
            self.request_files(q);
        }
        if let Some((at, _, _)) = &self.shell_complete_due
            && Instant::now() >= *at
            && let Some((_, cwd, line)) = self.shell_complete_due.take()
        {
            self.request_shell_complete(cwd, line);
        }
        if self.sessions_due.is_some_and(|at| Instant::now() >= at) {
            self.sessions_due = None;
            if matches!(&self.dialog, Some(Dialog::List(d)) if d.kind == Kind::Sessions) {
                self.request_sessions_history();
            }
        }
        if !matches!(&self.dialog, Some(Dialog::List(d)) if d.kind == Kind::Sessions) {
            self.sessions_due = None;
            self.history_filtered = None;
            self.history_page_inflight = false;
        }
        if self.mcp_poll_at.is_some_and(|at| Instant::now() >= at) {
            self.refresh_mcp();
        }
        let shown = self.sidebar_shown();
        if shown && !self.sidebar_was_shown {
            self.refresh_mcp();
        }
        self.sidebar_was_shown = shown;
        self.toasts.gc();
        for v in self.views.values_mut() {
            if v.chat.drag_tick() {
                self.dirty = true;
            }
        }
    }
}

/// Finds a live session by exact name / id, else a unique case-insensitive name / id match.
pub fn match_session<'a>(live: &'a [SessionInfo], q: &str) -> Result<&'a SessionInfo, String> {
    let q = q.trim().trim_matches('"');
    let live: Vec<&SessionInfo> = live.iter().filter(|s| s.live).collect();
    if let Some(s) = live.iter().find(|s| s.id == q || s.name == q) {
        return Ok(s);
    }
    let lq = q.to_lowercase();
    let m: Vec<&&SessionInfo> = live
        .iter()
        .filter(|s| s.name.to_lowercase() == lq || s.id.to_lowercase() == lq)
        .collect();
    match m.as_slice() {
        [s] => Ok(s),
        [] => Err(format!("No live session named \"{q}\"")),
        _ => Err(format!(
            "\"{q}\" matches {} sessions — use the exact name or id",
            m.len()
        )),
    }
}

/// Returns `(token_start, token_end, query_before_cursor)` if `cursor` is inside or at the end
/// of a `/token` (at start of text or preceded by whitespace, with no `/` or `\` in the body).
fn slash_token_at(text: &str, cursor: usize) -> Option<(usize, usize, &str)> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let before = &text[..cursor];
    let token_start = before
        .rfind(char::is_whitespace)
        .map(|i| i + before[i..].chars().next().map_or(1, char::len_utf8))
        .unwrap_or(0);
    if cursor <= token_start || !text[token_start..].starts_with('/') {
        return None;
    }
    let after = &text[cursor..];
    let token_end = after
        .find(char::is_whitespace)
        .map(|i| cursor + i)
        .unwrap_or(text.len());
    let body = &text[token_start + 1..token_end];
    if body.contains('/') || body.contains('\\') {
        return None;
    }
    Some((token_start, token_end, &text[token_start + 1..cursor]))
}

/// True when `trimmed` looks like a single-token `/command` (`^/[A-Za-z][A-Za-z0-9_-]*$`).
fn is_single_slash_token(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix('/') else {
        return false;
    };
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Block-letter logo shared by the welcome screen and the exit screen.
pub const LOGO: [&str; 3] = ["█▀▀▄ █▀▀▀ █▀▀▀", "█▄▄▀ █▀▀  █▀▀ ", "█  █ █▄▄▄ █   "];

/// Exit screen (opencode style): logo, session line, resume command. ANSI truecolor.
fn epilogue_text(info: &SessionInfo, resumable: bool) -> String {
    let ansi = |c: Color| match c {
        Color::Rgb(r, g, b) => format!("\x1b[38;2;{r};{g};{b}m"),
        _ => String::new(),
    };
    let (reset, bold) = ("\x1b[0m", "\x1b[1m");
    let (primary, muted) = (ansi(theme::PRIMARY), ansi(theme::MUTED));
    let mut out = String::new();
    for l in LOGO {
        // Left two letters in primary, the last one muted (like opencode's two-tone wordmark).
        let split = l
            .char_indices()
            .nth(LOGO_PRIMARY_CHARS)
            .map(|x| x.0)
            .expect("logo lines are longer than LOGO_PRIMARY_CHARS");
        let (a, b) = l.split_at(split);
        out.push_str(&format!(
            "  {primary}{a}{reset}{muted}{}{reset}\n",
            b.trim_end()
        ));
    }
    out.push('\n');
    let row = |label: &str, value: &str| {
        format!("  {muted}{label:<EPILOGUE_LABEL_WIDTH$}{reset}{bold}{value}{reset}")
    };
    if resumable {
        let session = crate::util::session_label(info);
        out.push_str(&row("Session", &session));
        out.push('\n');
        out.push_str(&row("Continue", &format!("ref -s {}", info.id)));
        out.push_str("\n\n");
    }
    out
}

/// Images of a restored prompt: those in the response, else the queued row's own.
fn restored_images(
    result: &Value,
    queued_images: Vec<ImageData>,
) -> Vec<(ImageData, Option<String>)> {
    let images = response_images(result);
    if !images.is_empty() {
        return images;
    }
    queued_images
        .into_iter()
        .filter(|i| !i.is_stub())
        .map(|i| (i, None))
        .collect()
}

/// `images` of an `Undo` / `RemoveQueued` response (to put back into the editor).
fn response_images(result: &Value) -> Vec<(ImageData, Option<String>)> {
    let list: Vec<ref_proto::NamedImage> = result
        .get("images")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    list.into_iter()
        .filter(|i| !i.image.is_stub())
        .map(|i| (i.image, i.name))
        .collect()
}

/// Best fuzzy score of a command's name or aliases against `q`, with the label to show.
/// The canonical name wins ties (aliases are only shown when they match better).
fn best_command_match(c: &Cmd, q: &str) -> Option<(i64, String)> {
    let mut best: Option<(i64, &str)> = None;
    for n in std::iter::once(c.name).chain(c.aliases.iter().copied()) {
        if let Some(s) = text::fuzzy_score(n, q)
            && best.is_none_or(|b| s > b.0)
        {
            best = Some((s, n));
        }
    }
    let (score, n) = best?;
    let label = if n == c.name {
        format!("/{}", c.name)
    } else {
        format!("/{n} → /{}", c.name)
    };
    Some((score, label))
}

fn live_key(sid: &str) -> String {
    format!("{LIVE_KEY_PREFIX}{sid}")
}

fn find_model<'a>(
    models: &'a [ref_proto::ModelInfo],
    m: &ModelRef,
) -> Option<&'a ref_proto::ModelInfo> {
    models
        .iter()
        .find(|x| x.provider == m.provider && x.id == m.model)
}

/// Dialog marker: a filled dot for the selected row, blank otherwise.
fn selected_marker(on: bool) -> (String, Color) {
    let glyph = if on { SELECTED_GLYPH } else { " " };
    (glyph.into(), theme::PRIMARY)
}

/// Returns true for pre-release versions (e.g. `0.2.7-rc.7`), false for stable or `-dev` builds.
pub(crate) fn is_prerelease_version(v: &str) -> bool {
    let core = v.trim().split('+').next().unwrap_or("");
    let Some((_, pre)) = core.split_once('-') else {
        return false;
    };
    if pre.is_empty() {
        return false;
    }
    let core_lower = core.to_ascii_lowercase();
    !core_lower.ends_with("-dev") && !core_lower.contains("-dev.")
}

fn normalize_tag(tag: &str) -> &str {
    let t = tag.trim();
    t.strip_prefix('v')
        .or_else(|| t.strip_prefix('V'))
        .unwrap_or(t)
}

fn same_tag_and_name(tag: &str, name: &str) -> bool {
    normalize_tag(tag).eq_ignore_ascii_case(normalize_tag(name))
}

fn parse_release_timestamp_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        && let Some(ndt) = date.and_hms_opt(0, 0, 0)
    {
        return Some(ndt.and_utc().timestamp_millis());
    }
    None
}

/// Formats an ISO-8601 release timestamp using the app-wide `text::fmt_ago` helper.
pub(crate) fn format_release_relative_at(raw: &str, now_ms: i64) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match parse_release_timestamp_ms(trimmed) {
        Some(ms) => text::fmt_ago(ms, now_ms),
        None => trimmed.to_string(),
    }
}

/// Formats an ISO-8601 release timestamp as `Mon D, YYYY HH:MM:SS` in `tz` (or `Mon D, YYYY` if date-only).
pub(crate) fn format_release_datetime_in<Tz: chrono::TimeZone>(raw: &str, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return dt
            .with_timezone(tz)
            .format("%b %-d, %Y %H:%M:%S")
            .to_string();
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return date.format("%b %-d, %Y").to_string();
    }
    trimmed.to_string()
}

pub(crate) fn format_release_datetime(raw: &str) -> String {
    format_release_datetime_in(raw, &chrono::Local)
}

fn format_release_notes_markdown(rel: &ReleaseSummary) -> String {
    let heading = if rel.name.trim().is_empty() {
        rel.tag.as_str()
    } else {
        rel.name.trim()
    };
    let mut md = format!("# {heading}\n");
    let mut meta = Vec::new();
    if !rel.tag.is_empty() {
        meta.push(format!("`{}`", rel.tag));
    }
    let published = format_release_datetime(&rel.published_at);
    if !published.is_empty() {
        meta.push(format!("*Published: {published}*"));
    }
    meta.push(if rel.prerelease {
        "*Pre-release*".to_string()
    } else {
        "*Stable*".to_string()
    });
    if rel.is_current {
        meta.push("*Current*".to_string());
    }
    if !meta.is_empty() {
        md.push_str(&meta.join(" · "));
        md.push('\n');
    }
    if !rel.html_url.is_empty() {
        md.push_str(&format!("{}\n", rel.html_url));
    }
    md.push('\n');
    if rel.body.trim().is_empty() {
        md.push_str("_No release notes provided._");
    } else {
        md.push_str(rel.body.trim());
    }
    md
}
fn config_agents(config: &Option<ServerConfigInfo>) -> &[ref_proto::AgentInfo] {
    config.as_ref().map(|c| c.agents.as_slice()).unwrap_or(&[])
}

fn config_models(config: &Option<ServerConfigInfo>) -> &[ref_proto::ModelInfo] {
    config.as_ref().map(|c| c.models.as_slice()).unwrap_or(&[])
}

fn parse_field<T: serde::de::DeserializeOwned>(v: &Value, key: &str) -> Result<T, String> {
    let field = v.get(key).ok_or_else(|| format!("missing `{key}`"))?;
    serde_json::from_value(field.clone()).map_err(|e| format!("invalid `{key}`: {e}"))
}

fn session_info_of(result: &Value) -> Result<SessionInfo, String> {
    parse_field(result, "session")
}

fn text_of(result: &Value) -> Result<&str, String> {
    result
        .get("text")
        .ok_or_else(|| "missing `text`".to_string())?
        .as_str()
        .ok_or_else(|| "invalid `text`".to_string())
}

fn flag_of(result: &Value, key: &str) -> bool {
    result.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn sessions_of(v: &Value) -> Result<Vec<SessionInfo>, String> {
    parse_field(v, "sessions")
}

fn history_total_of(result: &Value, offset: usize, page_len: usize) -> usize {
    result
        .get("total")
        .and_then(Value::as_u64)
        .map_or(offset + page_len, |n| n as usize)
}

fn append_unique_sessions(dst: &mut Vec<SessionInfo>, page: Vec<SessionInfo>) {
    let seen: HashSet<String> = dst.iter().map(|s| s.id.clone()).collect();
    for item in page {
        if !seen.contains(&item.id) {
            dst.push(item);
        }
    }
}

fn upsert_unique_sessions(dst: &mut Vec<SessionInfo>, page: Vec<SessionInfo>) {
    let mut index: HashMap<String, usize> = dst
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id.clone(), i))
        .collect();
    for item in page {
        if let Some(&i) = index.get(&item.id) {
            dst[i] = item;
        } else {
            index.insert(item.id.clone(), dst.len());
            dst.push(item);
        }
    }
}

fn format_cd_dir(path: &str) -> String {
    let mut display = text::tilde(path).replace('\\', "/");
    if is_bare_drive(&display) || !display.ends_with('/') {
        display.push('/');
    }
    display
}

fn normalize_cd_target(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let sep = if p.ends_with('\\') { '\\' } else { '/' };
    let trimmed = p.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return sep.to_string();
    }
    if is_bare_drive(trimmed) {
        return format!("{trimmed}{sep}");
    }
    trimmed.to_string()
}

fn is_fs_root(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    if path == "/" || path == "\\" {
        return true;
    }
    let trimmed = path.trim_end_matches(['/', '\\']);
    if is_bare_drive(trimmed) {
        return true;
    }
    std::path::Path::new(path).parent().is_none()
}

fn resolved_parent_dir(resolved_dir: &str) -> Option<String> {
    if resolved_dir.is_empty() || is_fs_root(resolved_dir) {
        return None;
    }
    if has_drive_prefix(resolved_dir) {
        let norm = resolved_dir.replace('\\', "/");
        let trimmed = norm.trim_end_matches('/');
        let idx = trimmed.rfind('/')?;
        let parent = &trimmed[..idx];
        if is_bare_drive(parent) {
            return Some(format!("{parent}/"));
        }
        #[cfg(windows)]
        return Some(parent.replace('/', "\\"));
        #[cfg(not(windows))]
        return Some(parent.to_string());
    }
    let parent = std::path::Path::new(resolved_dir).parent()?;
    let s = parent.to_string_lossy();
    (!s.is_empty()).then(|| s.into_owned())
}

fn cd_parent_nav(raw: &str, resolved_dir: &str) -> String {
    if let Some(parent) = resolved_parent_dir(resolved_dir) {
        return format_cd_dir(&parent);
    }
    if !resolved_dir.is_empty() && is_fs_root(resolved_dir) {
        return raw.to_string();
    }
    let sp = split_dir_query(raw.trim());
    let sep = if sp.display_prefix.ends_with('\\') {
        '\\'
    } else {
        '/'
    };
    if sp.display_prefix.is_empty() || sp.display_prefix == "./" || sp.display_prefix == ".\\" {
        format!("..{sep}")
    } else {
        format!("{}..{sep}", sp.display_prefix)
    }
}

fn is_tilde_or_rooted_path(p: &str) -> bool {
    std::path::Path::new(p).is_absolute()
        || p == "~"
        || p.starts_with("~/")
        || p.starts_with("~\\")
        || has_drive_root_prefix(p)
}

pub(crate) fn expand_home_path(raw: &str) -> std::path::PathBuf {
    if raw == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    std::path::PathBuf::from(raw)
}

fn format_goal_summary(goal: Option<&SessionGoal>) -> String {
    let Some(g) = goal.filter(|g| !g.is_empty()) else {
        return "Goal cleared".to_string();
    };
    let has_text = !g.text.trim().is_empty();
    let file_count = g.files.len();
    match (has_text, file_count) {
        (true, 0) => format!(
            "Goal updated: {}",
            text::truncate(&text::one_line(&g.text), 60)
        ),
        (false, n) => {
            let word = if n == 1 { "file" } else { "files" };
            format!("Goal updated: {n} {word}")
        }
        (true, n) => {
            let word = if n == 1 { "file" } else { "files" };
            format!(
                "Goal updated: {} ({n} {word})",
                text::truncate(&text::one_line(&g.text), 48)
            )
        }
    }
}

fn format_goal_display(goal: Option<&SessionGoal>) -> String {
    let Some(g) = goal.filter(|g| !g.is_empty()) else {
        return "No goal set (use /goal text <text> or /goal add <path>)".to_string();
    };
    let mut parts = Vec::new();
    if !g.text.trim().is_empty() {
        parts.push(format!("text: {}", text::one_line(&g.text)));
    }
    if !g.files.is_empty() {
        let names: Vec<String> = g.files.iter().map(|p| text::tilde(p)).collect();
        parts.push(format!("files ({}): {}", g.files.len(), names.join(", ")));
    }
    format!("Goal — {}", parts.join(" · "))
}

fn find_goal_file_index(files: &[String], cwd: &str, raw: &str) -> Result<usize, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Goal file path must not be empty.".into());
    }
    if let Some(i) = files.iter().position(|f| f == trimmed) {
        return Ok(i);
    }
    let expanded = expand_home_path(trimmed);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        std::path::Path::new(cwd).join(expanded)
    };
    let canonical = dunce::canonicalize(&joined)
        .unwrap_or(joined)
        .to_string_lossy()
        .into_owned();
    if let Some(i) = files.iter().position(|f| *f == canonical) {
        return Ok(i);
    }
    let has_sep = trimmed.contains('/') || trimmed.contains('\\');
    if !has_sep {
        let matches: Vec<usize> = files
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                std::path::Path::new(f.as_str())
                    .file_name()
                    .and_then(|n| n.to_str())
                    == Some(trimmed)
            })
            .map(|(i, _)| i)
            .collect();
        match matches.as_slice() {
            [only] => return Ok(*only),
            [] => {}
            many => {
                let list: Vec<&str> = many.iter().map(|&i| files[i].as_str()).collect();
                return Err(format!(
                    "Goal file name \"{trimmed}\" is ambiguous. Candidates: {}",
                    list.join(", ")
                ));
            }
        }
    }
    Err(format!("Goal file is not in the current goal: {trimmed}"))
}

const MAX_JUMP_PROBES: u8 = 8;

fn tool_matches_kind(tool_name: Option<&str>, kind: ToolMatchKind) -> bool {
    match kind {
        ToolMatchKind::PeerMessage => matches!(tool_name, Some("send_message" | "resume_session")),
        ToolMatchKind::SpawnChild => matches!(tool_name, Some("create_session")),
    }
}

fn find_matching_tool_seq(
    loaded_start: u64,
    messages: &[Message],
    kind: ToolMatchKind,
    needle: &str,
) -> Option<u64> {
    if needle.is_empty() {
        return None;
    }
    for (i, m) in messages.iter().enumerate().rev() {
        if m.role != Role::Assistant {
            continue;
        }
        for p in &m.parts {
            let Part::Tool {
                name, output, meta, ..
            } = p
            else {
                continue;
            };
            if !tool_matches_kind(Some(name.as_str()), kind) {
                continue;
            }
            let meta_key = match kind {
                ToolMatchKind::PeerMessage => "message_id",
                ToolMatchKind::SpawnChild => "session_id",
            };
            let meta_match = meta
                .as_ref()
                .and_then(|x| x.get(meta_key))
                .and_then(Value::as_str)
                .is_some_and(|v| v.trim() == needle);
            let out_match = output.as_deref().is_some_and(|o| o.contains(needle));
            if meta_match || out_match {
                return Some(loaded_start + i as u64);
            }
        }
    }
    None
}

fn part_is_cross_session_tool(part: &Part) -> bool {
    matches!(
        part,
        Part::Tool { name, .. } if crate::ui::message::is_cross_session_tool(name)
    )
}

fn message_has_cross_session_links(m: &Message) -> bool {
    matches!(
        m.source,
        ref_proto::MessageSource::Peer { .. } | ref_proto::MessageSource::Spawn { .. }
    ) || m.parts.iter().any(part_is_cross_session_tool)
}

fn layout_meta_has_cross_session_links(meta: &ref_proto::MessageLayoutMeta) -> bool {
    matches!(
        meta.source_kind.as_str(),
        ref_proto::SOURCE_KIND_PEER | ref_proto::SOURCE_KIND_SPAWN
    ) || meta.parts.iter().any(|p| {
        p.kind == ref_proto::PART_KIND_TOOL
            && p.tool
                .as_deref()
                .is_some_and(crate::ui::message::is_cross_session_tool)
    })
}

fn snapshot_has_cross_session_links(snap: &SessionSnapshot) -> bool {
    snap.messages.iter().any(message_has_cross_session_links)
        || snap
            .layout_metas
            .iter()
            .any(layout_meta_has_cross_session_links)
}

fn event_has_cross_session_links(ev: &SessionEvent) -> bool {
    match ev {
        SessionEvent::Message { message } => message_has_cross_session_links(message),
        SessionEvent::Part { part, .. } => part_is_cross_session_tool(part),
        SessionEvent::Reset {
            messages,
            layout_metas,
            ..
        } => {
            messages.iter().any(message_has_cross_session_links)
                || layout_metas.iter().any(layout_meta_has_cross_session_links)
        }
        _ => false,
    }
}
