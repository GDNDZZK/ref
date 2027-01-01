//! Wire protocol shared by `ref-server` (backend) and `ref` (TUI frontend).
//!
//! Transport: WebSocket, one JSON object per text frame.
//! Client -> server: [`ClientFrame`]. Server -> client: [`ServerFrame`].
//! All timestamps are unix epoch milliseconds.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use ts_rs::TS;

/// Version of the wire protocol, reported in the `Hello` response (`"protocol"`).
/// Adding fields or requests does not change it, whereas incompatible changes (or a minimum
/// client/server feature baseline that the server enforces) bump it. The server requires
/// `Hello.version == PROTOCOL_VERSION` (except for `ref-server-cli`) and does not downgrade its
/// frames to an older client's version: a client built for another version cannot rely on
/// matching semantics. Version 3 added questions; version 4 added structured error codes,
/// edit/write permission previews, structured edit warnings, and strict version negotiation;
/// version 5 adds config profile management, hot reload, binary completions, and `ListDirs` files;
/// version 6 adds lightweight layout metadata, sequence range paging, `RetryNow`, and Stash groups;
/// version 7 adds remote config subscriptions and external config profile paths;
/// version 8 adds reset previews and revision-checked edits that preserve subscriptions.
/// A v7 server would detach a subscription on save. Run matching clients and server.
pub const PROTOCOL_VERSION: u32 = 8;

/// Display version of the ref build: `REF_VERSION` env var (injected by CI from the git tag,
/// e.g. `0.2.6-rc.4`) when non-empty, else `<CARGO_PKG_VERSION>-dev`.
pub const APP_VERSION: &str = match option_env!("REF_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

/// Target triple injected by CI on tag releases (`REF_RELEASE_TARGET`), or `None` for local/dev builds.
pub const RELEASE_TARGET: Option<&str> = match option_env!("REF_RELEASE_TARGET") {
    Some(v) if !v.is_empty() => Some(v),
    _ => None,
};

/// True when built from a release tag with a known `REF_RELEASE_TARGET` and non-`-dev` version.
pub fn is_release_build() -> bool {
    RELEASE_TARGET.is_some() && !APP_VERSION.contains("-dev")
}

/// The error of a `QuestionReply` for a question that is not pending (answered elsewhere
/// already). Clients compare with `ERR_NO_PENDING_QUESTION` first, falling back to this text.
pub const NO_PENDING_QUESTION: &str = "No pending question with that id.";

/// The error of a `PermissionReply` for a request that is not pending.
pub const NO_PENDING_PERMISSION: &str = "No pending permission request with that id.";

/// Machine-readable error codes carried in `ServerFrame::Response::code`.
pub const ERR_NO_PENDING_QUESTION: &str = "no_pending_question";
pub const ERR_NO_PENDING_PERMISSION: &str = "no_pending_permission";
pub const ERR_NOT_FOUND: &str = "not_found";
pub const ERR_DIR_NOT_FOUND: &str = "dir_not_found";
pub const ERR_PROTOCOL_MISMATCH: &str = "protocol_mismatch";
pub const ERR_READ_ONLY: &str = "read_only";
pub const ERR_NO_RESTORE_OFFER: &str = "no_restore_offer";
pub const ERR_CONFIG_STALE: &str = "config_stale";
pub const ERR_CONFIG_UNAVAILABLE: &str = "config_unavailable";
pub const ERR_CONFIG_CONFLICT: &str = "config_conflict";
pub const ERR_CONFIG_TRUST_REQUIRED: &str = "config_trust_required";
pub const ERR_INVALID_RESET: &str = "invalid_reset";
pub const ERR_CONFIG_COMMIT_UNKNOWN: &str = "config_commit_unknown";

fn home_from(
    home_env: Option<std::ffi::OsString>,
    os_home: impl FnOnce() -> Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    home_env
        .filter(|h| !h.is_empty())
        .map(Into::into)
        .or_else(os_home)
        .ok_or_else(|| "HOME is not set".to_string())
}

fn home() -> Result<std::path::PathBuf, String> {
    home_from(std::env::var_os("HOME"), dirs::home_dir)
}

/// Runtime state dir: `$REF_STATE_DIR` | `$XDG_STATE_HOME/ref` | `~/.local/state/ref`.
/// Instance files live in `<state_dir>/instances/<pid>.json`.
pub fn state_dir() -> Result<std::path::PathBuf, String> {
    if let Some(d) = std::env::var_os("REF_STATE_DIR") {
        return Ok(d.into());
    }
    match std::env::var_os("XDG_STATE_HOME") {
        Some(x) if !x.is_empty() => Ok(std::path::PathBuf::from(x).join("ref")),
        _ => Ok(home()?.join(".local/state/ref")),
    }
}

/// Persistent data dir: `$REF_DATA_DIR` | `$XDG_DATA_HOME/ref` | `~/.local/share/ref`.
/// Sessions live in `<data_dir>/sessions/<id>.json`.
pub fn data_dir() -> Result<std::path::PathBuf, String> {
    if let Some(d) = std::env::var_os("REF_DATA_DIR") {
        return Ok(d.into());
    }
    match std::env::var_os("XDG_DATA_HOME") {
        Some(x) if !x.is_empty() => Ok(std::path::PathBuf::from(x).join("ref")),
        _ => Ok(home()?.join(".local/share/ref")),
    }
}

pub fn instances_dir() -> Result<std::path::PathBuf, String> {
    Ok(state_dir()?.join("instances"))
}

/// Epoch milliseconds now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock is before 1970")
        .as_millis() as i64
}

// ---------------------------------------------------------------------------
// Instance discovery
// ---------------------------------------------------------------------------

/// Loopback host names and the any-address, as written in `InstanceInfo::bind` / `allow_hosts`.
pub const LOOPBACK_V4: &str = "127.0.0.1";
pub const LOOPBACK_V6: &str = "::1";
pub const LOCALHOST: &str = "localhost";
pub const ANY_V4: &str = "0.0.0.0";

/// `InstanceInfo::idle_timeout` that makes the backend exit as soon as the last frontend leaves.
pub const IDLE_EXIT_NOW: i64 = 0;

/// `InstanceInfo::idle_timeout` that keeps the backend running after its last frontend leaves.
pub const IDLE_NEVER: i64 = -1;

/// Written by the server to `<state_dir>/instances/<pid>.json`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct InstanceInfo {
    pub pid: u32,
    pub port: u16,
    /// Address the server is bound to (e.g. `127.0.0.1` or `0.0.0.0`).
    pub bind: String,
    /// Hosts allowed to connect (IPs / hostnames, `*` = any).
    pub allow_hosts: Vec<String>,
    /// Idle timeout in seconds, or `IDLE_EXIT_NOW` / `IDLE_NEVER`.
    pub idle_timeout: i64,
    pub started_at: i64,
    pub version: String,
    /// Shared secret clients must present (`?token=` query or `Hello.token`).
    pub token: String,
    /// Read-only observer secret (`?token=` or `Hello.token`). Not exposed to browsers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(skip)]
    pub observer_token: Option<String>,
}

// ---------------------------------------------------------------------------
// Core data model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default, TS)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

impl ModelRef {
    /// `provider/model` (variant not included).
    pub fn key(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }
    /// Parses `provider/model` or `provider/model#variant`.
    pub fn parse(s: &str) -> Option<ModelRef> {
        let (pm, variant) = match s.rsplit_once('#') {
            Some((a, b)) => (a, Some(b.to_string())),
            None => (s, None),
        };
        let (p, m) = pm.split_once('/')?;
        if p.is_empty() || m.is_empty() {
            return None;
        }
        Some(ModelRef {
            provider: p.into(),
            model: m.into(),
            variant,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionStatus {
    #[default]
    Idle,
    /// Waiting for / streaming an LLM response.
    Busy,
    /// Executing tools.
    Running,
    /// Blocked on a user permission decision.
    WaitingPermission,
    /// Blocked on the user's answer to a `question` tool call.
    WaitingQuestion,
    /// LLM request failed; will retry at `next_at`.
    Retrying {
        attempt: u32,
        next_at: i64,
        error: String,
    },
    /// Automatic compaction in progress.
    Compacting,
}

impl SessionStatus {
    pub fn is_idle(&self) -> bool {
        matches!(self, SessionStatus::Idle)
    }
}

/// Session goal: optional inline text and/or attached files (UTF-8 text or images)
/// read fresh from disk and injected into the first user prompt of each context epoch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SessionGoal {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

impl SessionGoal {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.files.is_empty()
    }
}

/// Partial update to a session's goal (`None` leaves the corresponding field unchanged).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct GoalUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub files: Option<Vec<String>>,
}

impl GoalUpdate {
    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.files.is_none()
    }
}

/// Snapshot of a session's goal injected into the first user prompt of an epoch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct GoalInjection {
    /// Formatted `<session_goal>` block injected before the user prompt text.
    pub text: String,
    /// Images read fresh from disk for image files in the goal; replaced by stubs on the wire.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageData>,
}

/// A goal file read fresh from disk for preview (`GetGoalFile`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GoalFileContent {
    Text {
        path: String,
        bytes: u64,
        text: String,
    },
    Image {
        path: String,
        bytes: u64,
        image: ImageData,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct SessionInfo {
    pub id: String,
    /// Peer name; arbitrary unicode, unique among live sessions.
    pub name: String,
    pub title: String,
    pub agent: String,
    pub model: ModelRef,
    pub cwd: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub status: SessionStatus,
    /// Number of frontends directly attached (foreground if > 0). Watchers are not counted.
    pub attached: u32,
    /// Whether the session is currently loaded in the backend (live) or only on disk.
    pub live: bool,
    /// Session that created this one via `create_session`, if any.
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub must_report: bool,
    #[serde(default)]
    pub context: ContextUsage,
    /// Current todo list (set by the `todo` tool).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<Todo>,
    /// When the current run started (epoch ms); `None` while idle. Frontends show the working
    /// time from this, so it survives switching sessions and covers unattached ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_since: Option<i64>,
    /// Error that ended the last run; cleared when the next run starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// When the session was pinned (epoch ms); `None` when not pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<i64>,
    /// When the session was last closed (epoch ms); `None` while live or for pre-v5 records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
    /// Session goal (inline text and/or files injected at the start of each context epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<SessionGoal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl TodoStatus {
    /// Every status, in the order they are shown.
    pub const ALL: [TodoStatus; 4] = [
        TodoStatus::Pending,
        TodoStatus::InProgress,
        TodoStatus::Completed,
        TodoStatus::Cancelled,
    ];

    /// The serialized name of the status.
    pub fn as_str(self) -> &'static str {
        match self {
            TodoStatus::Pending => "pending",
            TodoStatus::InProgress => "in_progress",
            TodoStatus::Completed => "completed",
            TodoStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct Todo {
    pub content: String,
    #[serde(default)]
    pub status: TodoStatus,
}

impl SessionInfo {
    pub fn is_foreground(&self) -> bool {
        self.attached > 0
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, TS)]
pub struct ContextUsage {
    /// Tokens used by the last request (input + cache + output).
    pub used: u64,
    /// Max context window.
    pub max: u64,
    /// Recommended compaction threshold.
    pub recommend: u64,
    /// Threshold at which automatic compaction kicks in.
    pub auto: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, TS)]
pub struct Usage {
    /// Uncached input tokens.
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    #[serde(default)]
    pub reasoning: u64,
}

impl Usage {
    pub fn total_context(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

/// Where a user-role message came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSource {
    /// Typed by a human in a frontend.
    #[default]
    Human,
    /// Delivered from another session through `send_message`.
    Peer {
        from_id: String,
        from_name: String,
        msg_id: String,
    },
    /// Prompt given by the creating session through `create_session`.
    Spawn { from_id: String, from_name: String },
    /// Automatic reminder injected by the harness (e.g. must_report).
    Reminder,
    /// Summary that replaced older context (compaction). Messages BEFORE the last Compaction
    /// message stay in the transcript (visible to users) but are no longer sent to the model.
    Compaction,
    /// Output of a `!command` shell invocation by the user.
    Shell,
    /// Directory-scoped instruction files (e.g. `AGENTS.md`) loaded dynamically when `read` accesses a subdirectory.
    Instructions { paths: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct Message {
    pub id: String,
    pub role: Role,
    /// Creation time.
    pub time: i64,
    /// Completion time (assistant), if finished.
    #[serde(default)]
    pub time_end: Option<i64>,
    #[serde(default)]
    pub source: MessageSource,
    pub parts: Vec<Part>,
    /// Model that produced this message (assistant only).
    #[serde(default)]
    pub model: Option<ModelRef>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub usage: Option<Usage>,
    /// Error text if the turn ended with an error / abort.
    #[serde(default)]
    pub error: Option<String>,
    /// Goal block injected on the first user prompt of a context epoch (initialization or after compaction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_context: Option<GoalInjection>,
}

impl Message {
    /// Raw text of the message (text parts joined), used for "copy raw".
    pub fn raw_text(&self) -> String {
        let mut out = String::new();
        for p in &self.parts {
            if let Part::Text { text, .. } = p {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(text);
            }
        }
        out
    }

    /// Replaces every image by a stub (see [`ImageData`]).
    pub fn strip_image_data(&mut self) {
        if let Some(goal) = self.goal_context.as_mut() {
            for (n, img) in goal.images.iter_mut().enumerate() {
                img.make_stub(goal_image_id(&self.id, n));
            }
        }
        for (i, p) in self.parts.iter_mut().enumerate() {
            p.strip_image_data(&self.id, i);
        }
    }

    /// Images attached to a prompt (`Image` parts) with their names, in order.
    pub fn prompt_images(&self) -> Vec<NamedImage> {
        self.parts
            .iter()
            .filter_map(|p| match p {
                Part::Image { image, name } => Some(NamedImage {
                    image: image.clone(),
                    name: name.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// The image a stub id (see [`ImageData::id`]) of this message points to.
    pub fn image(&self, image_id: &str) -> Option<&ImageData> {
        if let Some((msg, n)) = parse_goal_image_id(image_id) {
            if msg != self.id {
                return None;
            }
            return self.goal_context.as_ref()?.images.get(n);
        }
        let (msg, part, n) = parse_image_id(image_id)?;
        if msg != self.id {
            return None;
        }
        match self.parts.get(part)? {
            Part::Image { image, .. } if n == 0 => Some(image),
            Part::Tool { images, .. } => images.get(n),
            _ => None,
        }
    }
}

const BASE64_CHARS_PER_GROUP: usize = 4;
const BASE64_BYTES_PER_GROUP: usize = 3;

/// Decoded size in bytes of standard base64 text with `=` padding.
fn base64_decoded_len(data: &str) -> u64 {
    let pad = data.bytes().rev().take_while(|&b| b == b'=').count();
    (data.len() / BASE64_CHARS_PER_GROUP * BASE64_BYTES_PER_GROUP).saturating_sub(pad) as u64
}

/// Separates the fields of an image stub id (see [`ImageData::id`]).
const IMAGE_ID_SEPARATOR: char = ':';

/// Marker segment in a stub id for images attached to a [`GoalInjection`].
const GOAL_IMAGE_MARKER: &str = "g";

/// Builds the stub id `<message id>:<part index>:<image index>` (see [`ImageData::id`]).
pub fn image_id(message_id: &str, part: usize, n: usize) -> String {
    let sep = IMAGE_ID_SEPARATOR;
    format!("{message_id}{sep}{part}{sep}{n}")
}

/// Builds the stub id `<message id>:g:<image index>` for a goal image (see [`ImageData::id`]).
pub fn goal_image_id(message_id: &str, n: usize) -> String {
    let sep = IMAGE_ID_SEPARATOR;
    format!("{message_id}{sep}{GOAL_IMAGE_MARKER}{sep}{n}")
}

/// Splits an image stub id into message id, part index and image index.
pub fn parse_image_id(id: &str) -> Option<(&str, usize, usize)> {
    let mut it = id.rsplitn(3, IMAGE_ID_SEPARATOR);
    let n = it.next()?.parse().ok()?;
    let part = it.next()?.parse().ok()?;
    Some((it.next()?, part, n))
}

/// Splits a goal image stub id (`<message id>:g:<image index>`) into message id and image index.
pub fn parse_goal_image_id(id: &str) -> Option<(&str, usize)> {
    let mut it = id.rsplitn(3, IMAGE_ID_SEPARATOR);
    let n = it.next()?.parse().ok()?;
    let marker = it.next()?;
    if marker != GOAL_IMAGE_MARKER {
        return None;
    }
    Some((it.next()?, n))
}

/// `<message id>:m<part index>:<lowercase SHA-256 of the parsed Markdown destination>`.
/// This locates a candidate; the server must still bind and authorize it.
pub fn parse_markdown_image_id(id: &str) -> Option<(&str, usize, &str)> {
    let mut fields = id.rsplitn(3, IMAGE_ID_SEPARATOR);
    let digest = fields.next()?;
    let index = fields.next()?.strip_prefix('m')?;
    let message = fields.next()?;
    if message.is_empty() || index.starts_with('+') || (index.len() > 1 && index.starts_with('0')) {
        return None;
    }
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    Some((message, index.parse().ok()?, digest))
}

/// Message id part of an image stub id (see [`ImageData::id`]).
pub fn image_message_id(image_id: &str) -> Option<&str> {
    image_id.rsplitn(3, IMAGE_ID_SEPARATOR).nth(2)
}

/// Frontends never receive image bytes in messages: the server replaces each image by a stub
/// (empty `data`, with `id` and `size`) to keep snapshots and events small. `GetImage` with
/// the `id` returns the bytes; `Undo` / `RemoveQueued` return those of the prompt they remove.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct ImageData {
    pub mime: String,
    /// Base64 (standard alphabet, no data: prefix). Empty in stubs.
    pub data: String,
    /// Stubs only: opaque id for `GetImage` (`<message id>:<part index>:<image index>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Stubs only: decoded size in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

impl ImageData {
    pub fn new(mime: impl Into<String>, data: impl Into<String>) -> Self {
        ImageData {
            mime: mime.into(),
            data: data.into(),
            id: None,
            size: None,
        }
    }

    /// True if the bytes were left out (see the type docs).
    pub fn is_stub(&self) -> bool {
        self.data.is_empty()
    }

    /// Stub of this image with the given id.
    fn make_stub(&mut self, id: String) {
        if !self.is_stub() {
            self.size = Some(base64_decoded_len(&self.data));
            self.data = String::new();
        }
        self.id = Some(id);
    }
}

/// An image with its optional file name, as returned by `Undo` / `RemoveQueued`.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct NamedImage {
    #[serde(flatten)]
    pub image: ImageData,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    /// Arguments still streaming from the model.
    Streaming,
    /// Waiting for user approval.
    AwaitingPermission,
    /// Waiting the configured pre-execution delay.
    Delayed,
    Running,
    Done,
    Error,
    Denied,
    Cancelled,
}

impl ToolState {
    pub fn is_final(self) -> bool {
        matches!(
            self,
            ToolState::Done | ToolState::Error | ToolState::Denied | ToolState::Cancelled
        )
    }
}

// `Part::Tool` is much larger than the other variants. Boxing it would change every place that
// builds or matches parts for a small memory saving, so the size difference is accepted.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
        #[serde(default)]
        time: i64,
    },
    Reasoning {
        text: String,
        #[serde(default)]
        time: i64,
        #[serde(default)]
        time_end: Option<i64>,
        /// Opaque provider data needed to replay this block (signature, encrypted content, ...).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_data: Option<Value>,
    },
    Image {
        #[serde(flatten)]
        image: ImageData,
        #[serde(default)]
        name: Option<String>,
    },
    Tool {
        call_id: String,
        name: String,
        #[serde(default)]
        purpose: String,
        /// Parsed arguments (without `purpose`). While streaming this may be `Null`.
        #[serde(default)]
        input: Value,
        /// Raw argument JSON as streamed by the model.
        #[serde(default)]
        raw_input: String,
        state: ToolState,
        #[serde(default)]
        output: Option<String>,
        /// Extra structured info for display (e.g. diff, exit code, `warnings: [string]` on `edit`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageData>,
        #[serde(default)]
        time: i64,
        #[serde(default)]
        time_end: Option<i64>,
        /// When state == Delayed: epoch ms at which execution starts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_at: Option<i64>,
        /// Opaque provider data (e.g. responses API item id).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_data: Option<Value>,
    },
}

impl Part {
    /// Replaces the images of part `index` of message `message_id` by stubs (see [`ImageData`]).
    pub fn strip_image_data(&mut self, message_id: &str, index: usize) {
        match self {
            Part::Image { image, .. } => image.make_stub(image_id(message_id, index, 0)),
            Part::Tool { images, .. } => {
                for (n, i) in images.iter_mut().enumerate() {
                    i.make_stub(image_id(message_id, index, n));
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    Text { text: String },
    Reasoning { text: String },
    ToolInput { text: String },
}

/// Kind of system notification a frontend can ask for (see `Request::SetNotify`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum NotifyKind {
    /// A tool call is waiting for a permission decision.
    Permission,
    /// The model asked the user a question (`detail`: the first question, shortened).
    Question,
    /// A run finished normally and the session is idle again.
    TurnDone,
    /// A run ended with a final error (retries do not count; user aborts are not reported).
    TurnError,
}

/// What an `edit` or `write` would change, computed when permission is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct EditPreview {
    /// Unified diff in the same format as `meta.diff` of the finished tool.
    pub diff: String,
    pub added: u32,
    pub removed: u32,
    /// True when `diff` was cut to fit the preview limit; `added`/`removed` still count all lines.
    pub truncated: bool,
}

/// Pending permission request shown to the user.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PermissionRequest {
    pub session_id: String,
    pub message_id: String,
    pub call_id: String,
    pub tool: String,
    pub purpose: String,
    /// Full input parameters (purpose stripped).
    pub input: Value,
    pub time: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub preview: Option<EditPreview>,
}
/// One choice of a [`Question`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct QuestionOption {
    /// Display text, one to five words.
    pub label: String,
    /// What choosing it means.
    pub description: String,
    /// Preselected when the question is shown (single choice: where the cursor starts).
    #[serde(default)]
    pub default: bool,
}

/// One question of a `question` tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct Question {
    /// The complete question.
    pub question: String,
    /// Very short label (at most 30 characters), used for the tab of a multi-question dialog.
    pub header: String,
    pub options: Vec<QuestionOption>,
    /// More than one option may be chosen.
    #[serde(default)]
    pub multiple: bool,
    /// The user may type an answer of their own, shown as a last row after the options.
    #[serde(default = "default_true")]
    pub custom: bool,
}

fn default_true() -> bool {
    true
}

/// A pending `question` tool call shown to the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct QuestionRequest {
    pub session_id: String,
    pub message_id: String,
    pub call_id: String,
    pub questions: Vec<Question>,
    pub time: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentInfo {
    pub name: String,
    pub description: String,
    pub model: Option<ModelRef>,
    /// Can be created by other sessions.
    pub creatable: bool,
    /// Can create / close other sessions.
    pub can_spawn: bool,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ModelInfo {
    pub provider: String,
    pub provider_name: String,
    pub id: String,
    pub name: String,
    pub context: u64,
    pub output: u64,
    pub images: bool,
    pub reasoning: bool,
    pub variants: Vec<String>,
}

impl ModelInfo {
    pub fn model_ref(&self, variant: Option<String>) -> ModelRef {
        ModelRef {
            provider: self.provider.clone(),
            model: self.id.clone(),
            variant,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CommandInfo {
    pub name: String,
    pub description: String,
    /// Source: "builtin" | "config" | "skill" | "mcp".
    pub source: String,
}

/// One shell completion candidate returned by [`Request::CompleteShell`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellCompletionItem {
    pub value: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// Values of [`McpServerStatus::status`].
pub const MCP_CONNECTED: &str = "connected";
pub const MCP_CONNECTING: &str = "connecting";
pub const MCP_FAILED: &str = "failed";
pub const MCP_DISABLED: &str = "disabled";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct McpServerStatus {
    pub name: String,
    /// One of `MCP_CONNECTED`, `MCP_CONNECTING`, `MCP_FAILED`, `MCP_DISABLED`.
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
    /// Tool names as exposed to the model (`<server>_<tool>`).
    #[serde(default)]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ServerConfigInfo {
    pub agents: Vec<AgentInfo>,
    pub default_agent: String,
    pub models: Vec<ModelInfo>,
    /// User-defined slash commands (config `command`), expanded server side.
    pub commands: Vec<CommandInfo>,
    /// MCP server status lines: (name, status text).
    pub mcp: Vec<(String, String)>,
    /// TUI-related settings passed through from config (`tui` key), free-form.
    #[serde(default)]
    pub tui: Value,
    /// Non-fatal problems found while loading the merged config.
    #[serde(default)]
    pub warnings: Vec<String>,
}

pub const DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES: u32 = 60;
pub const MIN_SUBSCRIPTION_INTERVAL_MINUTES: u32 = 5;

fn default_subscription_interval_minutes() -> u32 {
    DEFAULT_SUBSCRIPTION_INTERVAL_MINUTES
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConfigSubscriptionInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub name: Option<String>,
    pub url: String,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default = "default_subscription_interval_minutes")]
    pub interval_minutes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub update_on_startup: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConfigSubscription {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub name: Option<String>,
    pub url: String,
    pub auto_update: bool,
    pub interval_minutes: u32,
    pub update_on_startup: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub last_checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub last_updated_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub last_error: Option<String>,
}

/// Saved edits for the selected subscription. No baseline or patch values are exposed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SubscriptionEdits {
    // Opaque server token scoped to this file, binding and generation.
    pub revision: String,
    pub status: EditStatus,
    pub changes: Vec<ConfigChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum EditStatus {
    Ready,
    Conflict,
    TrustRequired,
    BaselineMissing,
    Drift,
    Damaged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConfigChange {
    // Opaque saved operation ID. Draft-only changes have no ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub id: Option<String>,
    // Literal object keys, not a dotted path or JSON Pointer.
    pub path: Vec<String>,
    pub kind: ChangeKind,
    pub blocked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Set,
    Added,
    Removed,
}

/// Reset saved operations by ID and draft-only changes by key segments, or reset all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResetTarget {
    Items {
        ids: Vec<String>,
        draft_paths: Vec<Vec<String>>,
    },
    All,
}

impl<'de> Deserialize<'de> for ResetTarget {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Serde ignores extra fields on internally tagged unit variants, even with
        // deny_unknown_fields. Decode `all` as an empty struct to reject mixed targets.
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
        enum Target {
            Items {
                ids: Vec<String>,
                draft_paths: Vec<Vec<String>>,
            },
            All {},
        }

        Ok(match Target::deserialize(deserializer)? {
            Target::Items { ids, draft_paths } => Self::Items { ids, draft_paths },
            Target::All {} => Self::All,
        })
    }
}

/// Unsaved draft only; the selected file and its revision have not changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ConfigResetPreview {
    pub file: String,
    pub revision: String,
    pub raw_text: String,
    // Cumulative IDs to carry into the next preview or explicit save.
    pub release_ids: Vec<String>,
    pub changes: Vec<ConfigChange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ConfigFileEntry {
    /// File name in the global config directory (or registered path for external configs).
    pub file: String,
    /// True for the currently active profile.
    pub active: bool,
    /// False when the file has not been created on disk yet.
    pub exists: bool,
    /// Optional human label from `profiles.json` or top-level `"$name"` in the JSON object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub label: Option<String>,
    /// Short summary, e.g. `"2 providers · anthropic/claude-sonnet-4-5"`.
    pub summary: String,
    pub modified_at: i64,
    pub size: u64,
    /// True when the file lives outside the global config directory.
    #[serde(default)]
    pub is_external: bool,
    /// Optional remote subscription metadata for this config file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub subscription: Option<ConfigSubscription>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct ConfigFilesInfo {
    /// Directory holding `ref.json` and `ref.json.<num>.bak`.
    pub config_dir: String,
    /// All profiles: `"ref.json"` first, then `"ref.json.<num>.bak"` ordered by `num` ascending.
    pub files: Vec<ConfigFileEntry>,
    /// Which file's content is returned below.
    pub selected_file: String,
    /// Raw UTF-8 text of `selected_file` (`"{}\n"` when `ref.json` does not exist yet).
    pub raw_text: String,
    /// Parsed raw JSON object (WITHOUT `{env:...}` or `{file:...}` expansion!), or `Null` on syntax error.
    pub parsed: Value,
    /// Syntax error if `raw_text` is not valid JSONC object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub parse_error: Option<String>,
    /// For every `{env:VAR}` referenced in `parsed`, whether `VAR` is currently non-empty in server env (never leaks values).
    pub env_status: BTreeMap<String, bool>,
    /// True if `ref.jsonc` exists in `config_dir` (which loads after `ref.json`).
    pub has_jsonc_override: bool,
    /// `$REF_CONFIG` or `$OPENCODE_CONFIG` path if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub env_config_override: Option<String>,
    /// Active project-level config files for the queried `cwd`, if any.
    pub project_overrides: Vec<String>,
    /// Non-fatal warnings from loading the effective merged config.
    pub warnings: Vec<String>,
    // Present only for a selected subscription.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub subscription_edits: Option<SubscriptionEdits>,
}

/// Values of [`PartLayoutMeta::kind`].
pub const PART_KIND_TEXT: &str = "text";
pub const PART_KIND_REASONING: &str = "reasoning";
pub const PART_KIND_IMAGE: &str = "image";
pub const PART_KIND_TOOL: &str = "tool";

/// Values of [`MessageLayoutMeta::source_kind`].
pub const SOURCE_KIND_HUMAN: &str = "human";
pub const SOURCE_KIND_PEER: &str = "peer";
pub const SOURCE_KIND_SPAWN: &str = "spawn";
pub const SOURCE_KIND_REMINDER: &str = "reminder";
pub const SOURCE_KIND_COMPACTION: &str = "compaction";
pub const SOURCE_KIND_SHELL: &str = "shell";
pub const SOURCE_KIND_INSTRUCTIONS: &str = "instructions";

/// Name of the built-in `todo` tool (special-cased in layout metadata and UI).
pub const TOOL_TODO: &str = "todo";

/// Default and maximum message page sizes for `Attach` / `Messages`.
pub const PAGE_DEFAULT: usize = 100;
pub const PAGE_MAX: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PartLayoutMeta {
    /// "text" | "reasoning" | "image" | "tool"
    pub kind: String,
    #[serde(default)]
    pub chars: u32,
    #[serde(default)]
    pub lines: u32,
    #[serde(default)]
    pub code_blocks: u16,
    #[serde(default)]
    pub code_lines: u32,
    #[serde(default)]
    pub tables: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub tool: Option<String>,
    #[serde(default)]
    pub tool_lines: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MessageLayoutMeta {
    pub seq: u64,
    pub id: String,
    pub role: Role,
    /// "human" | "peer" | "spawn" | "reminder" | "compaction" | "shell" | "instructions"
    #[serde(default)]
    pub source_kind: String,
    #[serde(default)]
    pub has_error: bool,
    #[serde(default)]
    pub parts: Vec<PartLayoutMeta>,
}

fn source_kind(src: &MessageSource) -> &'static str {
    match src {
        MessageSource::Human => SOURCE_KIND_HUMAN,
        MessageSource::Peer { .. } => SOURCE_KIND_PEER,
        MessageSource::Spawn { .. } => SOURCE_KIND_SPAWN,
        MessageSource::Reminder => SOURCE_KIND_REMINDER,
        MessageSource::Compaction => SOURCE_KIND_COMPACTION,
        MessageSource::Shell => SOURCE_KIND_SHELL,
        MessageSource::Instructions { .. } => SOURCE_KIND_INSTRUCTIONS,
    }
}

fn count_lines(s: &str) -> u32 {
    if s.is_empty() {
        0
    } else {
        s.split('\n').count().min(u32::MAX as usize) as u32
    }
}

fn fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    (count >= 3).then_some((ch, count))
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    trimmed
        .chars()
        .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn analyze_markdown(text: &str) -> (u16, u32, u16) {
    let mut code_blocks: u16 = 0;
    let mut code_lines: u32 = 0;
    let mut tables: u16 = 0;
    let mut fence: Option<(char, usize)> = None;
    let mut prev_has_pipe = false;
    let mut in_table = false;

    for line in text.split('\n') {
        if let Some((fch, flen)) = fence {
            let trimmed = line.trim_start();
            let count = trimmed.chars().take_while(|&c| c == fch).count();
            let closes = count >= flen && trimmed[count * fch.len_utf8()..].trim().is_empty();
            if closes {
                fence = None;
            } else {
                code_lines = code_lines.saturating_add(1);
            }
            prev_has_pipe = false;
            in_table = false;
            continue;
        }
        if let Some(marker) = fence_marker(line) {
            fence = Some(marker);
            code_blocks = code_blocks.saturating_add(1);
            prev_has_pipe = false;
            in_table = false;
            continue;
        }
        let has_pipe = line.contains('|');
        if prev_has_pipe && is_table_separator(line) {
            if !in_table {
                tables = tables.saturating_add(1);
                in_table = true;
            }
        } else if !(in_table && has_pipe) {
            in_table = false;
        }
        prev_has_pipe = has_pipe;
    }
    (code_blocks, code_lines, tables)
}

/// Computes lightweight [`MessageLayoutMeta`] from an in-memory [`Message`].
pub fn compute_layout_meta(seq: u64, msg: &Message) -> MessageLayoutMeta {
    let parts = msg
        .parts
        .iter()
        .map(|p| match p {
            Part::Text { text, .. } => {
                let (code_blocks, code_lines, tables) = analyze_markdown(text);
                PartLayoutMeta {
                    kind: PART_KIND_TEXT.into(),
                    chars: text.chars().count().min(u32::MAX as usize) as u32,
                    lines: count_lines(text),
                    code_blocks,
                    code_lines,
                    tables,
                    tool: None,
                    tool_lines: 0,
                    width: None,
                    height: None,
                }
            }
            Part::Reasoning { text, .. } => PartLayoutMeta {
                kind: PART_KIND_REASONING.into(),
                chars: text.chars().count().min(u32::MAX as usize) as u32,
                lines: count_lines(text),
                code_blocks: 0,
                code_lines: 0,
                tables: 0,
                tool: None,
                tool_lines: 0,
                width: None,
                height: None,
            },
            Part::Image { .. } => PartLayoutMeta {
                kind: PART_KIND_IMAGE.into(),
                chars: 0,
                lines: 0,
                code_blocks: 0,
                code_lines: 0,
                tables: 0,
                tool: None,
                tool_lines: 0,
                width: None,
                height: None,
            },
            Part::Tool {
                name,
                purpose,
                input,
                output,
                meta,
                ..
            } => {
                let lines = if name == TOOL_TODO {
                    input
                        .get("todos")
                        .and_then(|v| v.as_array())
                        .map_or(0, Vec::len)
                } else if let Some(diff) = meta
                    .as_ref()
                    .and_then(|m| m.get("diff"))
                    .and_then(|v| v.as_str())
                {
                    diff.lines().count()
                } else {
                    output.as_deref().map_or(0, |o| o.lines().count())
                };
                let tool_lines = lines.min(u16::MAX as usize) as u16;
                let chars = (purpose.chars().count()
                    + output.as_deref().map_or(0, |o| o.chars().count()))
                .min(u32::MAX as usize) as u32;
                PartLayoutMeta {
                    kind: PART_KIND_TOOL.into(),
                    chars,
                    lines: tool_lines as u32,
                    code_blocks: 0,
                    code_lines: 0,
                    tables: 0,
                    tool: Some(name.clone()),
                    tool_lines,
                    width: None,
                    height: None,
                }
            }
        })
        .collect();

    MessageLayoutMeta {
        seq,
        id: msg.id.clone(),
        role: msg.role,
        source_kind: source_kind(&msg.source).into(),
        has_error: msg.error.is_some(),
        parts,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct StashMember {
    pub session_id: String,
    pub position: u32,
    pub info: SessionInfo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct StashGroup {
    pub id: String,
    pub name: String,
    pub locked: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub members: Vec<StashMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SessionSnapshot {
    pub info: SessionInfo,
    /// The newest messages (one page, see `Attach`); older ones via `Messages`.
    pub messages: Vec<Message>,
    /// Older messages exist before `messages[0]`.
    #[serde(default)]
    pub more_before: bool,
    #[serde(default)]
    pub total_messages: u64,
    #[serde(default)]
    pub start_seq: u64,
    /// Metadata for messages in `0..start_seq` (older than `messages[0]`), ordered by `seq`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layout_metas: Vec<MessageLayoutMeta>,
    // 0-based sequence index of the last compaction summary message, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub last_compaction_seq: Option<u64>,
    pub pending_permissions: Vec<PermissionRequest>,
    #[serde(default)]
    pub pending_questions: Vec<QuestionRequest>,
    /// Messages waiting in the session's queue (not yet in `messages`), any source; human
    /// prompts are removable with `RemoveQueued`.
    #[serde(default)]
    pub queued: Vec<Message>,
}

// ---------------------------------------------------------------------------
// Client -> Server
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ClientFrame {
    /// Correlation id; server answers with `ServerFrame::Response { id }`.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub id: Option<u64>,
    #[serde(flatten)]
    pub req: Request,
}

/// Values of `Request::PeerCommand.command`.
pub const PEER_COMMAND_PEERS: &str = "peers";
pub const PEER_COMMAND_NAME: &str = "peers-name";
pub const PEER_COMMAND_INBOX: &str = "peers-inbox";
pub const PEER_COMMAND_OUTBOX: &str = "peers-outbox";

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "op", rename_all = "snake_case")]
#[ts(optional_fields = nullable)]
pub enum Request {
    /// Must be the first frame. Registers the frontend and its working directory.
    /// -> `{server_version, protocol, instance, cwd, readonly?, restore_offer?}`
    /// (`restore_offer`: `RestoreOffer | null`, absent on read-only connections).
    Hello {
        client: String,
        version: u32,
        cwd: String,
        #[serde(default)]
        token: Option<String>,
        /// Notification kinds this connection is willing to show; empty = none.
        #[serde(default)]
        notify: Vec<NotifyKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_pid: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relaunch_args: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_cwd: Option<String>,
    },
    /// -> `{config: ServerConfigInfo}`
    GetConfig {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
    },
    /// Live sessions. -> `{sessions: [SessionInfo]}`
    ListSessions,
    /// Persisted sessions (newest first). -> `{sessions: [SessionInfo], total: usize}`
    ListHistory {
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        offset: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        exclude_live: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        creator: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        query: Option<String>,
    },
    /// -> `{session: SessionInfo}`. Does not attach.
    CreateSession {
        cwd: String,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        model: Option<ModelRef>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        goal: Option<SessionGoal>,
    },
    /// Attach to a session (loading it from disk if necessary).
    /// `foreground = true` counts as a direct connection; `false` = watch only.
    /// -> `{snapshot: SessionSnapshot}`, then events stream. The snapshot holds the newest
    /// `limit` messages (default and max: see `Messages`), fewer if they are large.
    Attach {
        session_id: String,
        foreground: bool,
        #[serde(default)]
        limit: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        goal: Option<GoalUpdate>,
    },
    /// A page of older messages (via `before`) or a `[start_seq, end_seq)` sequence range:
    /// up to `limit` (default 100, max 1000; fewer once the page exceeds about 1 MiB).
    /// -> `{messages: [Message], more_before, start_seq, end_seq}`
    Messages {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        before: Option<String>,
        /// Optional 0-based inclusive start sequence for range/jump queries.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        start_seq: Option<u64>,
        /// Optional 0-based exclusive end sequence for range/jump queries.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        end_seq: Option<u64>,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Stored image stub or bound Markdown preview (see `parse_markdown_image_id`). -> `{image: ImageData}`
    GetImage {
        session_id: String,
        image_id: String,
    },
    /// A goal file bound by a successful `create_session` / `resume_session` call, read fresh
    /// from disk. `path` must be one of the call's `meta.goal_files`. -> `{file: GoalFileContent}`
    GetGoalFile {
        session_id: String,
        message_id: String,
        call_id: String,
        path: String,
    },
    Detach {
        session_id: String,
    },
    /// Subscribe to every live background session (split view). -> `{sessions: [SessionInfo]}`
    WatchAll {
        enabled: bool,
    },
    /// -> `{queued, message_id}`. `queued` = the session was busy and the message waits in its
    /// queue until the next safe point (it can be withdrawn with `RemoveQueued` until then).
    Prompt {
        session_id: String,
        text: String,
        #[serde(default)]
        images: Vec<ImageData>,
    },
    /// Withdraw a queued (not yet delivered) message. -> `{removed, text, images: [NamedImage]}`;
    /// `removed` is false when it was already delivered (or is unknown).
    RemoveQueued {
        session_id: String,
        message_id: String,
    },
    /// Run `!command` on behalf of the user; output added to the conversation.
    Shell {
        session_id: String,
        command: String,
    },
    /// Stop the current turn (esc).
    Abort {
        session_id: String,
    },
    PermissionReply {
        session_id: String,
        call_id: String,
        allow: bool,
        /// Remember for the rest of the session for this tool.
        #[serde(default)]
        always: bool,
    },
    /// Answer a pending question. `answers` has one entry per question, in order; each entry
    /// lists the chosen labels or the typed text. `None` dismisses the question. The first
    /// reply wins; a later one fails with `ERR_NO_PENDING_QUESTION`.
    QuestionReply {
        session_id: String,
        call_id: String,
        #[serde(default)]
        answers: Option<Vec<Vec<String>>>,
    },
    SetModel {
        session_id: String,
        model: ModelRef,
    },
    SetAgent {
        session_id: String,
        agent: String,
    },
    Rename {
        session_id: String,
        name: String,
    },
    SetTitle {
        session_id: String,
        title: String,
    },
    /// Set or clear a live session's goal. -> `{session: SessionInfo}`
    SetGoal {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        goal: Option<SessionGoal>,
    },
    /// Change the session's working directory (`/cd`). `path` is absolute or relative to the
    /// current one; `~` is expanded. Rejected while the session is busy. A reminder telling the
    /// model about the change is appended (no LLM turn). -> `{session: SessionInfo}`
    SetCwd {
        session_id: String,
        path: String,
    },
    /// Manual compaction (/compact).
    Compact {
        session_id: String,
    },
    /// Remove the last human prompt and everything after it — or, with `message_id`, that
    /// message and everything after it. Files are not restored. -> `{text, images: [NamedImage]}`
    /// of the removed prompt (both empty unless it was a human prompt).
    Undo {
        session_id: String,
        #[serde(default)]
        message_id: Option<String>,
    },
    /// Unload a live session (it remains in history). Allowed for any session from a frontend.
    Close {
        session_id: String,
    },
    /// Delete a session from history permanently.
    Delete {
        session_id: String,
    },
    /// Expand a user-defined command into prompt text. -> `{text}`
    ExpandCommand {
        name: String,
        args: String,
        cwd: String,
    },
    /// Fuzzy file search for `@` mentions (gitignore-aware). -> `{files: [String]}` (relative paths, dirs end with `/`)
    ListFiles {
        cwd: String,
        query: String,
        #[serde(default)]
        limit: Option<usize>,
    },
    /// Rotate the session to the next variant of its model (or a given one). -> `{session: SessionInfo}`
    SetVariant {
        session_id: String,
        #[serde(default)]
        variant: Option<String>,
    },
    /// Write the transcript as markdown to `path` (server side). -> `{path}`
    Export {
        session_id: String,
        path: String,
    },
    /// Cross-session slash commands run for the user without an LLM turn.
    /// `command`: one of the `PEER_COMMAND_*` constants. -> `{text}`
    PeerCommand {
        session_id: String,
        command: String,
        #[serde(default)]
        args: String,
    },
    /// MCP servers for the connection's cwd config (or `cwd`). -> `{servers: [McpServerStatus]}`
    McpStatus {
        #[serde(default)]
        cwd: Option<String>,
    },
    /// Replace the notification kinds this connection wants (see `Hello.notify`). -> `{}`
    SetNotify {
        kinds: Vec<NotifyKind>,
    },
    /// Tell the backend whether the window / tab is in the foreground and which sessions it
    /// shows (one in a single-session view, all tiles in the split view). Send on every change.
    /// A `ServerFrame::Notify` is sent only when no connection shows the session. -> `{}`
    SetFocus {
        focused: bool,
        sessions: Vec<String>,
    },
    /// Sub-directories (and optionally files) of `path` for a picker: `~` is expanded and a
    /// relative path is taken from `cwd` (or the connection's cwd).
    /// -> `{path: <absolute, normalized>, dirs: [String], files: [String]}` (names only, sorted).
    /// A missing or non-directory path fails with `ERR_DIR_NOT_FOUND`.
    ListDirs {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
        #[serde(default)]
        include_files: bool,
    },
    /// Reload configuration across all live sessions and MCP servers. -> `{config: ServerConfigInfo, warnings: [String]}`
    ReloadConfig {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
    },
    /// Read global config profiles (`ref.json` and `ref.json.<num>.bak`). -> `ConfigFilesInfo`
    GetConfigFiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        file: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
    },
    /// Simulate a reset on the current draft without writing or refreshing. -> `ConfigResetPreview`
    PreviewConfigReset {
        file: String,
        expected_revision: String,
        content: String,
        release_ids: Vec<String>,
        target: ResetTarget,
    },
    /// Save the final draft without detaching a subscription. -> `ConfigFilesInfo`
    SaveConfigFile {
        file: String,
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
        // Required for existing subscriptions; omit for local files.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        expected_revision: Option<String>,
        // Release saved operations before applying the final content, not after.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        release_ids: Vec<String>,
    },
    /// Back up existing `ref.json` and create a new active `ref.json`. -> `ConfigFilesInfo`
    CreateConfigFile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        label: Option<String>,
        #[serde(default)]
        clone_current: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        file: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        subscription: Option<ConfigSubscriptionInput>,
    },
    /// Swap `ref.json.<num>.bak` into `ref.json`, backing up current `ref.json`. -> `ConfigFilesInfo`
    SelectConfigFile {
        file: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
    },
    /// Delete a backup profile or `ref.json` (promoting newest `.bak` if present). -> `ConfigFilesInfo`
    DeleteConfigFile {
        file: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        expected_revision: Option<String>,
    },
    /// Set, update, or clear a remote config subscription. -> `ConfigFilesInfo`
    SetConfigSubscription {
        file: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        subscription: Option<ConfigSubscriptionInput>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        expected_revision: Option<String>,
    },
    /// Fetch and refresh a subscribed config file immediately. -> `ConfigFilesInfo`
    RefreshConfigSubscription {
        file: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cwd: Option<String>,
    },
    /// Executable names on `$PATH` + shell builtins matching `query`. -> `{binaries: [String]}`
    ListBinaries {
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        limit: Option<usize>,
    },
    /// Shell subcommand / option / argument completions via the user's shell completion scripts.
    /// `cursor` is a UTF-8 byte offset into `line` (defaulting to `line.len()`); `limit` defaults
    /// to 50 (max 200); relative `cwd` resolves against the connection's `cwd`.
    /// -> `{items: [ShellCompletionItem]}` (empty when no shell spec or only generic file fallback).
    CompleteShell {
        cwd: String,
        line: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        cursor: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        limit: Option<usize>,
    },
    /// Immediately end the current retry backoff wait and start the next attempt. -> `{retried: bool}`
    RetryNow {
        session_id: String,
    },
    /// Immediately end the pre-execution delay of a delayed tool call and run it now.
    /// When `call_id` is given, only skips if that specific call is currently delayed.
    /// -> `{ran: bool}`
    RunToolNow {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        call_id: Option<String>,
    },
    /// List all stash groups ordered by recency. -> `{groups: [StashGroup]}`
    ListGroups,
    /// Stash every currently live session into a new group. -> `{group: Option<StashGroup>, groups: [StashGroup]}`
    StashAll {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        name: Option<String>,
    },
    /// Create a stash group with optional initial members. -> `{group: StashGroup, groups: [StashGroup]}`
    CreateGroup {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        name: Option<String>,
        #[serde(default)]
        session_ids: Vec<String>,
        #[serde(default)]
        stash_live: bool,
    },
    /// Rename an existing stash group. -> `{groups: [StashGroup]}`
    RenameGroup {
        group_id: String,
        name: String,
    },
    /// Toggle lock state of a stash group. -> `{groups: [StashGroup]}`
    SetGroupLocked {
        group_id: String,
        locked: bool,
    },
    /// Delete a stash group (sessions remain in history). -> `{groups: [StashGroup]}`
    DeleteGroup {
        group_id: String,
    },
    /// Add a session to a stash group at an optional 0-based position. -> `{groups: [StashGroup]}`
    AddToGroup {
        group_id: String,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        position: Option<u32>,
        #[serde(default = "default_true")]
        stash_live: bool,
    },
    /// Move a session within or between stash groups. -> `{groups: [StashGroup]}`
    MoveGroupMember {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        from_group_id: Option<String>,
        to_group_id: String,
        session_id: String,
        position: u32,
        #[serde(default = "default_true")]
        stash_live: bool,
    },
    /// Remove a member from a stash group (auto-deletes unlocked empty groups). -> `{groups: [StashGroup]}`
    RemoveFromGroup {
        group_id: String,
        session_id: String,
    },
    /// Merge `source_group_id` members into `target_group_id` and delete source. -> `{groups: [StashGroup]}`
    MergeGroups {
        source_group_id: String,
        target_group_id: String,
    },
    /// Restore all members of a stash group to background live sessions. -> `{restored_ids: [String], groups: [StashGroup]}`
    RestoreGroup {
        group_id: String,
    },
    /// Restore one member of a stash group to a background live session. -> `{restored: bool, groups: [StashGroup]}`
    RestoreGroupMember {
        group_id: String,
        session_id: String,
    },
    Shutdown,
    Ping,
    /// Pins or unpins a session (live or history).
    SetPinned {
        session_id: String,
        pinned: bool,
    },
    /// Resolve session ids or exact names against live sessions and persisted history.
    /// -> `{resolved: { [query]: string | null }}`
    ResolveSessions {
        queries: Vec<String>,
    },
    // Current update checker / updater status. -> `{status: UpdateStatusInfo}`
    GetUpdateStatus,
    // Trigger an update check against GitHub releases. -> `{status: UpdateStatusInfo, catalog?: ReleaseListPage}`
    CheckUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        force: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_prerelease: Option<bool>,
    },
    // Paginated GitHub release list. -> `ReleaseListPage`
    ListReleases {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        per_page: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_prerelease: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary_only: Option<bool>,
    },
    // Single GitHub release metadata and release notes by tag. -> `ReleaseSummary`
    GetReleaseNotes {
        tag: String,
    },
    // Download, verify, and apply a release update. -> `{status: UpdateStatusInfo}`
    ApplyUpdate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        include_prerelease: Option<bool>,
    },
    // Clear the post-update banner marker (`just_updated_from`). -> `{status: UpdateStatusInfo}`
    AckUpdated,
    /// Restore (`accept`) or drop the sessions of the `RestoreOffer`.
    /// -> `{restored_ids: [String], failed: [{session_id, name, error}]}`: `failed` lists the
    /// sessions that could not be restored, and why. Fails with `ERR_NO_RESTORE_OFFER` when there
    /// is no offer (any more).
    AnswerRestore {
        accept: bool,
    },
}

// ---------------------------------------------------------------------------
// Server -> Client
// ---------------------------------------------------------------------------

// `ServerFrame::Event` carries a whole `SessionEvent`; frames are short-lived, so it stays unboxed.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerFrame {
    Response {
        id: u64,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        result: Value,
        #[serde(default)]
        error: Option<String>,
        /// Machine-readable error code (`ERR_*` constants); only on `ok == false`, and not for
        /// every error.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        code: Option<String>,
    },
    Event {
        session_id: String,
        event: SessionEvent,
    },
    /// Live session list changed (sent to every client).
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    /// Transient notice for the user.
    Toast {
        level: ToastLevel,
        text: String,
    },
    /// A system notification for a connection that asked for `notify_kind` and whose user is not
    /// looking at the session. `detail`: tool name (permission), error text (turn_error),
    /// null (turn_done). Clients build the notification text themselves.
    Notify {
        session_id: String,
        /// Not called `kind`: that is the tag of `ServerFrame`.
        notify_kind: NotifyKind,
        session_title: String,
        detail: Option<String>,
    },
    /// Configuration was reloaded or modified; clients should refresh their config view.
    ConfigChanged {
        #[serde(default)]
        warnings: Vec<String>,
    },
    /// Stash groups changed (sent to every client).
    GroupsChanged {
        groups: Vec<StashGroup>,
    },
    /// Persisted history metadata changed (e.g. closed, deleted, pinned, or unpinned).
    HistoryChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        change: Option<HistoryChange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        total: Option<usize>,
    },
    // Broadcast when update status or download progress changes.
    UpdateStatus {
        status: UpdateStatusInfo,
    },
    // Broadcast right before the server replaces binaries and restarts/relaunches.
    UpdateApplying {
        from_version: String,
        to_version: String,
        relaunch: bool,
    },
    /// The restore offer changed (sent to every client). `offer: null`: it was answered or
    /// dropped, and `restored_ids` are the sessions the answer brought back.
    RestoreOffer {
        offer: Option<RestoreOffer>,
        #[serde(default)]
        restored_ids: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HistoryChange {
    Upserted { session: SessionInfo },
    Deleted { session_id: String },
    Pinned { session: SessionInfo },
    Reload,
}

/// Sessions that were open when ref-server last stopped, offered back until the user answers
/// (`Request::AnswerRestore`) or another session goes live.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct RestoreOffer {
    pub sessions: Vec<RestoreCandidate>,
    /// The session a frontend last attached in the foreground, when it is one of `sessions`:
    /// a client without a view of its own opens it once the sessions are restored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub viewed: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct RestoreCandidate {
    pub info: SessionInfo,
    /// Was working, waiting for permission / an answer, or had queued messages when the server
    /// stopped: restoring sends it a reminder and starts a turn. Otherwise it only comes back.
    pub interrupted: bool,
}

// Update phase reported in UpdateStatusInfo.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    Downloading,
    Verifying,
    Extracting,
    Applying,
    Error,
}

// Summary of one GitHub release entry in ReleaseListPage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ReleaseSummary {
    pub tag: String,
    pub name: String,
    pub body: String,
    pub published_at: String,
    pub html_url: String,
    pub prerelease: bool,
    pub is_current: bool,
    pub has_matching_asset: bool,
}

// Paginated release list returned by Request::ListReleases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ReleaseListPage {
    pub releases: Vec<ReleaseSummary>,
    pub page: u32,
    pub next_page: Option<u32>,
    pub has_more: bool,
    pub include_prerelease: bool,
}

// Current update status returned by update RPCs and ServerFrame::UpdateStatus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct UpdateStatusInfo {
    pub current_version: String,
    pub is_release_build: bool,
    pub release_target: Option<String>,
    pub latest_version: Option<String>,
    pub latest_tag: Option<String>,
    pub latest_url: Option<String>,
    pub latest_prerelease: bool,
    pub has_update: bool,
    pub can_apply_update: bool,
    pub cannot_apply_reason: Option<String>,
    pub phase: UpdatePhase,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub error: Option<String>,
    pub checked_at: Option<i64>,
    pub just_updated_from: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ToastLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    Info {
        info: SessionInfo,
    },
    /// New message appended (or full replacement of an existing one with the same id).
    Message {
        message: Message,
    },
    /// Part appended / replaced at `index` of `message_id`.
    Part {
        message_id: String,
        index: usize,
        part: Part,
    },
    /// Streaming delta for part `index`.
    Delta {
        message_id: String,
        index: usize,
        delta: Delta,
    },
    /// Message removed (undo, retry reset).
    Removed {
        message_id: String,
    },
    /// Whole history replaced (compaction, undo) — client should replace its list. Like a
    /// snapshot this carries only the newest page.
    Reset {
        messages: Vec<Message>,
        #[serde(default)]
        more_before: bool,
        #[serde(default)]
        total_messages: u64,
        #[serde(default)]
        start_seq: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        layout_metas: Vec<MessageLayoutMeta>,
        // 0-based sequence index of the last compaction summary message, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional = nullable)]
        last_compaction_seq: Option<u64>,
    },
    Permission {
        request: PermissionRequest,
    },
    /// The model asks the user a question (`WaitingQuestion`); see `QuestionReply`.
    Question {
        request: QuestionRequest,
    },
    /// The question with this call id was answered, dismissed or cancelled.
    QuestionResolved {
        call_id: String,
    },
    PermissionResolved {
        call_id: String,
    },
    /// The session's queue changed: every message (any source) still waiting for the next safe
    /// point, in delivery order. Delivered messages arrive as `Message` events.
    Queue {
        messages: Vec<Message>,
    },
    /// Human-readable error for the session (also stored in message.error when relevant).
    Error {
        text: String,
    },
    /// Streaming progress of a context compaction call (transient; not persisted).
    /// `reset` clears any prior partial buffer (start of a new attempt or retry).
    /// `done` clears the live stream when compaction finishes or aborts.
    CompactionStream {
        #[serde(default)]
        reset: bool,
        #[serde(default)]
        text_delta: String,
        #[serde(default)]
        reasoning_delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default)]
        done: bool,
    },
    /// Session closed / unloaded.
    Closed,
}

#[cfg(test)]
mod tests;
