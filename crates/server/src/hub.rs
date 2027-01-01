//! Hub: registry of live sessions and frontend connections, event routing, session-list
//! broadcasting (debounced) and the idle-timeout logic.

use crate::last_open::LastOpen;
use crate::mcp::McpManager;
use crate::session::{Session, SessionState};
use crate::store::Store;
use crate::util::lock;
use ref_config::Config;
use ref_proto::{
    HistoryChange, IDLE_EXIT_NOW, IDLE_NEVER, InstanceInfo, Message, NotifyKind, RestoreOffer,
    ServerFrame, SessionEvent, SessionInfo, SessionSnapshot, SessionStatus,
};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

pub type ConfigLoader = Arc<dyn Fn(&Path) -> Config + Send + Sync>;

fn default_loader() -> ConfigLoader {
    static LOADER: std::sync::OnceLock<ConfigLoader> = std::sync::OnceLock::new();
    LOADER
        .get_or_init(|| Arc::new(|cwd: &Path| Config::load(cwd)))
        .clone()
}

fn explicit_paths(
    home: Option<&Path>,
    cwd: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    ["OPENCODE_CONFIG", "REF_CONFIG"]
        .into_iter()
        .filter_map(env)
        .filter(|value| !value.trim().is_empty())
        .map(|value| {
            if let Some(home) = home {
                if value == "~" {
                    return home.to_owned();
                }
                if let Some(rest) = value.strip_prefix("~/") {
                    return home.join(rest);
                }
            }
            let path = PathBuf::from(value);
            if path.is_absolute() {
                path
            } else {
                cwd.join(path)
            }
        })
        .collect()
}

fn unsafe_layer() -> crate::api::ApiError {
    crate::api::ApiError::coded(
        ref_proto::ERR_CONFIG_UNAVAILABLE,
        "Unsafe configuration layer.",
    )
}

// Only explicit files with this narrow spelling may be considered outside
// the profile reader. A profile error is never a signal to try this route.
fn plain_leaf(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
}

fn plain_path(path: &Path) -> Result<(), crate::api::ApiError> {
    use std::path::Component;

    if !plain_leaf(path) {
        return Err(unsafe_layer());
    }
    for part in path.components() {
        let name = match part {
            Component::RootDir | Component::CurDir => continue,
            #[cfg(windows)]
            Component::Prefix(prefix) if matches!(prefix.kind(), std::path::Prefix::Disk(_)) => {
                // A drive-relative path like x:stream replaces the base on join.
                if !path.is_absolute() {
                    return Err(unsafe_layer());
                }
                continue;
            }
            Component::Normal(name) => name.to_str().ok_or_else(unsafe_layer)?.to_ascii_lowercase(),
            _ => return Err(unsafe_layer()),
        };
        // Reject reserved ancestors even through alternate spellings of the
        // root. The private store check also verifies the actual leaf.
        if name.chars().any(char::is_control)
            || name.ends_with([' ', '.'])
            || name.contains(':')
            || name.starts_with(".ref-subscriptions.")
            || name.ends_with(".tmp.json")
            || [
                ref_config::PROFILES_FILE,
                crate::subscriptions::SUBSCRIPTIONS_STATE_FILE,
                "subscriptions.lock",
                "subscriptions.txn",
                "update-check.json",
                "opencode.json",
                "opencode.jsonc",
                "config.json",
            ]
            .contains(&name.as_str())
        {
            return Err(unsafe_layer());
        }
        #[cfg(windows)]
        if name
            .split('~')
            .skip(1)
            .any(|s| s.starts_with(|c: char| c.is_ascii_digit()))
            || matches!(name.as_str(), "con" | "prn" | "aux" | "nul")
            || (name.len() == 4
                && (name.starts_with("com") || name.starts_with("lpt"))
                && name.as_bytes()[3].is_ascii_digit())
        {
            return Err(unsafe_layer());
        }
    }
    Ok(())
}

fn override_id(file: &std::fs::File) -> Result<(u64, u64), crate::api::ApiError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().map_err(|_| unsafe_layer())?;
        if !meta.is_file() || meta.nlink() != 1 || meta.ino() == 0 {
            return Err(unsafe_layer());
        }
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the live file and writable buffer outlive the call.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                != 0
            || info.nNumberOfLinks != 1
            || info.dwVolumeSerialNumber == 0
            || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0)
        {
            return Err(unsafe_layer());
        }
        Ok((
            info.dwVolumeSerialNumber.into(),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }
}

fn override_handle(path: &Path) -> Result<(std::fs::File, (u64, u64)), crate::api::ApiError> {
    crate::subscription_store::check_path(path)?;
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let handle = options.open(path).map_err(|_| unsafe_layer())?;
    let id = override_id(&handle)?;
    Ok((handle, id))
}

struct LocalOverride {
    handle: std::fs::File,
    id: (u64, u64),
    modified: std::time::SystemTime,
    len: u64,
    digest: [u8; 32],
}

impl LocalOverride {
    fn verify(&self, after: &Self) -> Result<(), crate::api::ApiError> {
        if self.id != after.id
            || self.modified != after.modified
            || self.len != after.len
            || self.digest != after.digest
            || override_id(&self.handle)? != self.id
        {
            return Err(unsafe_layer());
        }
        Ok(())
    }
}

fn independent_override(
    dir: &Path,
    home: Option<&Path>,
    manifest: &ref_config::ProfileManifest,
    requested: &Path,
    real: &Path,
) -> Result<LocalOverride, crate::api::ApiError> {
    use sha2::{Digest, Sha256};
    use std::io::{ErrorKind, Read};

    let unguarded = || {
        for path in [requested, real] {
            plain_path(path)?;
            if !path.is_absolute() {
                return Err(unsafe_layer());
            }
            for parent in path.ancestors().skip(1).filter(|p| p.is_absolute()) {
                if !parent.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    return Err(unsafe_layer());
                }
            }
            let lock = path
                .parent()
                .ok_or_else(unsafe_layer)?
                .join(".ref-subscriptions.lock");
            if !matches!(lock.symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound) {
                return Err(unsafe_layer());
            }
        }
        Ok(())
    };
    unguarded()?;
    let (mut handle, id) = override_handle(requested)?;
    if override_handle(real)?.1 != id
        || dunce::canonicalize(requested).map_err(|_| unsafe_layer())? != real
    {
        return Err(unsafe_layer());
    }
    // Compare every binding by object, not by extension, canonical spelling,
    // activity or content. No body is read while establishing independence.
    let mut seen = HashSet::new();
    let mut bindings = HashSet::new();
    for spec in &manifest.subscriptions {
        let target = crate::config_files::resolve_profile(dir, home, &spec.file)
            .map_err(|_| unsafe_layer())?;
        if target.path != ref_config::resolve_profile_path(dir, home, &spec.file)
            || !bindings.insert(target.state_key)
        {
            return Err(unsafe_layer());
        }
        crate::subscription_store::check_path(&target.path)?;
        match target.path.symlink_metadata() {
            Ok(_) => {
                let other = override_handle(&target.path)?.1;
                if other == id || !seen.insert(other) {
                    return Err(unsafe_layer());
                }
            }
            // A known absent, differently named leaf under a real directory
            // cannot be this open regular file. Never infer absence from a
            // failed canonicalization or a missing ancestor.
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let leaf = target
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or_else(unsafe_layer)?;
                if !leaf.is_ascii()
                    || !leaf.contains('.')
                    || leaf.contains('~')
                    || !target
                        .path
                        .parent()
                        .is_some_and(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
                {
                    return Err(unsafe_layer());
                }
            }
            Err(_) => return Err(unsafe_layer()),
        }
    }
    let meta = handle.metadata().map_err(|_| unsafe_layer())?;
    let modified = meta.modified().map_err(|_| unsafe_layer())?;
    let len = meta.len();
    let mut hash = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut remaining = len;
    loop {
        let n = handle.read(&mut buf).map_err(|_| unsafe_layer())?;
        if n == 0 {
            break;
        }
        remaining = remaining.checked_sub(n as u64).ok_or_else(unsafe_layer)?;
        hash.update(&buf[..n]);
    }
    let meta = handle.metadata().map_err(|_| unsafe_layer())?;
    if remaining != 0
        || len != meta.len()
        || modified != meta.modified().map_err(|_| unsafe_layer())?
        || override_id(&handle)? != id
        || override_handle(requested)?.1 != id
        || override_handle(real)?.1 != id
    {
        return Err(unsafe_layer());
    }
    unguarded()?;
    Ok(LocalOverride {
        handle,
        id,
        modified,
        len,
        digest: hash.finalize().into(),
    })
}

/// The base delay of the retry backoff in production: waits of 2, 4, 8 and 16 seconds.
pub const DEFAULT_RETRY_BASE: Duration = Duration::from_secs(2);

/// How long the `Sessions` broadcast waits for further changes before it is sent.
const SESSIONS_DEBOUNCE: Duration = Duration::from_millis(100);

/// Max queued frames per connection before it is dropped as too slow.
const MAX_QUEUE: usize = 10_000;

const GLOBAL_PREVIEWS: usize = 4;
const CONNECTION_PREVIEWS: usize = 2;
pub(crate) type PreviewPermits = (OwnedSemaphorePermit, OwnedSemaphorePermit);

// Item budgets, not byte limits. A slow connection cannot occupy the hub.
pub(crate) const CONNECTION_ATTACHES: usize = 4;
pub(crate) const GLOBAL_ATTACHES: usize = 8;
pub(crate) const CONNECTION_READS: usize = 4;
pub(crate) const GLOBAL_READS: usize = 16;
pub(crate) struct AttachPermits {
    pub(crate) _connection: OwnedSemaphorePermit,
    pub(crate) _global: OwnedSemaphorePermit,
}

#[derive(serde::Serialize)]
struct AttachResult<'a> {
    snapshot: &'a SessionSnapshot,
}

#[derive(serde::Serialize)]
struct AttachWireResponse<'a> {
    kind: &'static str,
    id: u64,
    ok: bool,
    result: AttachResult<'a>,
    error: Option<&'static str>,
}

// Keep the existing hot path inline. Box only the infrequent snapshot so
// its size does not become a per-delta cost.
#[allow(clippy::large_enum_variant)]
pub(crate) enum QueuedFrame {
    Regular(ServerFrame, Option<PreviewPermits>),
    Attach {
        id: u64,
        snapshot: Box<SessionSnapshot>,
        permits: AttachPermits,
    },
}

impl QueuedFrame {
    /// Called one item at a time, never under the queue or session lock.
    pub(crate) fn into_frame(self) -> (ServerFrame, Option<PreviewPermits>, Option<AttachPermits>) {
        match self {
            Self::Regular(frame, permits) => (frame, permits, None),
            Self::Attach {
                id,
                mut snapshot,
                permits,
            } => {
                crate::session::trim_snapshot_page_bytes(&mut snapshot);
                let frame = ServerFrame::Response {
                    id,
                    ok: true,
                    result: serde_json::json!({ "snapshot": snapshot }),
                    error: None,
                    code: None,
                };
                (frame, None, Some(permits))
            }
        }
    }

    /// Directly encodes into the wire JSON string without constructing an intermediate `Value`.
    /// Called one item at a time on the writer task, never under the queue or session lock.
    pub(crate) fn into_wire_json(
        self,
    ) -> (String, Option<PreviewPermits>, Option<AttachPermits>) {
        match self {
            Self::Regular(frame, permits) => {
                let txt = serde_json::to_string(&frame).expect("ServerFrame serializes");
                (txt, permits, None)
            }
            Self::Attach {
                id,
                mut snapshot,
                permits,
            } => {
                crate::session::trim_snapshot_page_bytes(&mut snapshot);
                let wire = AttachWireResponse {
                    kind: "response",
                    id,
                    ok: true,
                    result: AttachResult {
                        snapshot: &snapshot,
                    },
                    error: None,
                };
                let txt = serde_json::to_string(&wire).expect("Attach response serializes");
                (txt, None, Some(permits))
            }
        }
    }
}

#[derive(Clone)]
pub struct HubOptions {
    pub data_dir: PathBuf,
    /// Home dir for global instructions / skills discovery (None in tests).
    pub home: Option<PathBuf>,
    /// Global ref config directory holding `ref.json` and backups (`None` in tests unless set).
    pub config_dir: Option<PathBuf>,
    pub config_loader: ConfigLoader,
    /// Base delay of the LLM retry backoff (2s in production).
    pub retry_base: Duration,
    /// Maximum failed LLM attempts before giving up; `None` (production and `--mock`) retries
    /// indefinitely. For test harnesses only.
    pub retry_limit: Option<u32>,
    /// Max time to wait for MCP servers before the first request.
    pub mcp_wait: Duration,
    /// -1 never, 0 immediately, N seconds after the last frontend leaves.
    pub idle_timeout: i64,
    /// Mock mode: every working directory a client asks for is replaced by this one.
    pub(crate) sandbox_cwd: Option<PathBuf>,
    /// CLI arguments originally passed to `ref-server` (used to relaunch after update).
    pub server_args: Vec<String>,
    /// Working directory `ref-server` was started in (used to relaunch after update).
    pub server_cwd: Option<PathBuf>,
    /// True when running in `--mock` mode (disables auto-update).
    pub is_mock: bool,
    /// Runtime state directory (`<state_dir>` for update cache/resume/instance files).
    pub state_dir: Option<PathBuf>,
}

impl HubOptions {
    pub fn new(data_dir: PathBuf) -> HubOptions {
        HubOptions {
            data_dir,
            home: dirs::home_dir(),
            config_dir: None,
            config_loader: default_loader(),
            retry_base: DEFAULT_RETRY_BASE,
            retry_limit: None,
            mcp_wait: Duration::from_secs(30),
            idle_timeout: IDLE_NEVER,
            sandbox_cwd: None,
            server_args: Vec::new(),
            server_cwd: None,
            is_mock: false,
            state_dir: None,
        }
    }
}

/// Default global ref config directory: `$XDG_CONFIG_HOME/ref` (non-empty) or `~/.config/ref`.
pub fn default_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("ref"))
        .or_else(|| dirs::home_dir().map(|h| h.join(".config").join("ref")))
}

#[derive(Default)]
struct QueueState {
    frames: VecDeque<QueuedFrame>,
    stopped: bool,
}

/// Outgoing frame queue of one connection (coalesces consecutive deltas).
#[derive(Default)]
pub struct OutQueue {
    inner: Mutex<QueueState>,
    pub notify: Notify,
    pub overflow: AtomicBool,
}

impl OutQueue {
    pub fn push(&self, f: ServerFrame) {
        self.enqueue(f, None);
    }

    pub(crate) fn enqueue(&self, f: ServerFrame, permits: Option<PreviewPermits>) {
        self.push_item(QueuedFrame::Regular(f, permits));
    }

    pub(crate) fn enqueue_attach(
        &self,
        id: u64,
        snapshot: SessionSnapshot,
        permits: AttachPermits,
    ) {
        self.push_item(QueuedFrame::Attach {
            id,
            snapshot: Box::new(snapshot),
            permits,
        });
    }

    fn push_item(&self, item: QueuedFrame) {
        let mut state = lock(&self.inner);
        if state.stopped || self.overflow.load(Ordering::SeqCst) {
            return;
        }
        let q = &mut state.frames;
        if let QueuedFrame::Regular(
            ServerFrame::Event {
                session_id,
                event:
                    SessionEvent::Delta {
                        message_id,
                        index,
                        delta,
                    },
            },
            None,
        ) = &item
            && let Some(QueuedFrame::Regular(
                ServerFrame::Event {
                    session_id: s2,
                    event:
                        SessionEvent::Delta {
                            message_id: m2,
                            index: i2,
                            delta: d2,
                        },
                },
                None,
            )) = q.back_mut()
            && s2 == session_id
            && m2 == message_id
            && i2 == index
        {
            use ref_proto::Delta as D;
            match (d2, delta) {
                (D::Text { text: a }, D::Text { text: b })
                | (D::Reasoning { text: a }, D::Reasoning { text: b })
                | (D::ToolInput { text: a }, D::ToolInput { text: b }) => {
                    a.push_str(b);
                    return;
                }
                _ => {}
            }
        }
        q.push_back(item);
        if q.len() > MAX_QUEUE {
            self.overflow.store(true, Ordering::SeqCst);
        }
        drop(state);
        self.notify.notify_one();
    }

    pub fn drain(&self) -> Vec<ServerFrame> {
        self.take()
            .into_iter()
            .map(|item| item.into_frame().0)
            .collect()
    }

    /// Keep permits attached until the writer has actually sent the large replies.
    pub(crate) fn take(&self) -> VecDeque<QueuedFrame> {
        std::mem::take(&mut lock(&self.inner).frames)
    }

    pub(crate) fn stop(&self) {
        let pending = {
            let mut state = lock(&self.inner);
            state.stopped = true;
            std::mem::take(&mut state.frames)
        };
        drop(pending);
    }

    /// True if every queued frame is a delta (worth waiting a bit to coalesce more).
    pub(crate) fn only_deltas(&self) -> bool {
        let state = lock(&self.inner);
        !state.frames.is_empty()
            && state.frames.iter().all(|item| {
                matches!(
                    item,
                    QueuedFrame::Regular(
                        ServerFrame::Event {
                            event: SessionEvent::Delta { .. },
                            ..
                        },
                        None
                    )
                )
            })
    }
}

#[derive(Default)]
pub struct ConnState {
    pub hello: bool,
    pub(crate) initial_directory_pending: bool,
    /// Counts for the idle timeout (false for `ref-server --status/--stop` control clients).
    pub frontend: bool,
    /// True for read-only observer connections (enforces allowlist and skips non-observer broadcasts).
    pub readonly: bool,
    /// Whether the peer connected over a local loopback interface.
    pub is_local: bool,
    /// Client identifier from `Hello.client` (e.g. `ref-tui`, `ref-web`, `ref-gui`).
    pub client: String,
    /// Optional client process id from `Hello.client_pid`.
    pub client_pid: Option<u32>,
    /// Optional CLI arguments to relaunch this client after an update.
    pub relaunch_args: Vec<String>,
    /// Optional working directory of this client process.
    pub client_cwd: Option<String>,
    pub cwd: String,
    pub fg: HashSet<String>,
    pub watch: HashSet<String>,
    pub watch_all: bool,
    /// Notification kinds this connection wants (`Hello.notify`, `SetNotify`).
    pub notify: HashSet<NotifyKind>,
    /// The user's window is in the foreground (`SetFocus`).
    pub focused: bool,
    /// Sessions the window shows (`SetFocus`).
    pub shown: HashSet<String>,
    /// When the window last came to the front, as a hub stamp (see `Hub::next_stamp`); the
    /// connection time until the first `SetFocus`.
    pub(crate) focus_stamp: u64,
    /// In-flight socket attach request id per session id; used to drop superseded/detached attaches.
    pub(crate) pending_attach: HashMap<String, u64>,
}

impl ConnState {
    pub(crate) fn subscribed_to(&self, sid: &str) -> bool {
        self.hello && (self.watch_all || self.fg.contains(sid) || self.watch.contains(sid))
    }

    pub(crate) fn receives_broadcasts(&self) -> bool {
        self.hello && !self.readonly
    }
}

pub struct Conn {
    pub id: u64,
    pub out: OutQueue,
    pub st: Mutex<ConnState>,
    pub kill: CancellationToken,
    pub(crate) preview_slots: Arc<Semaphore>,
    pub(crate) attach_slots: Arc<Semaphore>,
    pub(crate) read_slots: Arc<Semaphore>,
}

impl Conn {
    pub fn lock(&self) -> MutexGuard<'_, ConnState> {
        lock(&self.st)
    }
    pub fn send(&self, f: ServerFrame) {
        if !self.kill.is_cancelled() {
            self.out.push(f);
        }
    }
}

/// Bookkeeping for `message_status`.
#[derive(Debug, Clone)]
pub(crate) struct PeerRecord {
    pub from_id: String,
    pub(crate) to_id: String,
    pub(crate) to_name: String,
    /// Epoch ms when sent.
    pub time: i64,
    /// First line of the message (for /peers-outbox).
    pub preview: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdleAction {
    Nothing,
    ShutdownNow,
    ShutdownAfter(u64),
}

/// Pure idle-timeout decision, evaluated when the number of connected frontends changes.
fn idle_action(timeout: i64, ever_connected: bool, connected: usize) -> IdleAction {
    if !ever_connected || connected > 0 || timeout < 0 {
        IdleAction::Nothing
    } else if timeout == IDLE_EXIT_NOW {
        IdleAction::ShutdownNow
    } else {
        IdleAction::ShutdownAfter(timeout as u64)
    }
}

/// A cached file list for `files_cache`, with the time it was built.
pub type FileList = (Instant, Arc<Vec<String>>);
pub(crate) type BinariesCacheKey = (OsString, Option<OsString>);
pub(crate) type BinariesCache = Option<(BinariesCacheKey, Instant, Arc<Vec<String>>)>;

#[derive(Default)]
struct IdleState {
    ever: bool,
    generation: u64,
}

const SESSION_DELETING: &str = "Session deletion is in progress. Please retry.";
const SESSION_BUSY: &str = "Session changed or busy. Please retry.";
pub(crate) const LOAD_UNAVAILABLE: &str = "Session not found or history unavailable.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidIntent {
    Close,
    Delete,
    Pin,
    #[cfg(test)]
    Stash,
    Restore,
}

/// A try-reservation, not a lock guard. Share the lease itself if work can
/// outlive its requester; never drop the last owner under `sessions`.
pub(crate) struct SidLease {
    hub: Arc<Hub>,
    pub(crate) sid: String,
    pub(crate) kind: SidIntent,
    owner: Arc<()>,
    pub(crate) vacant: bool,
    installed: AtomicBool,
}

pub(crate) type DeleteLease = SidLease;

pub(crate) struct LoadTicket {
    epoch: Arc<LoadEpoch>,
}

struct LoadEpoch {
    hub: Weak<Hub>,
    sid: String,
}

// Only the last strong reference runs this. A new caller may have replaced
// our dead Weak by the time we acquire the index; never invalidate its ticket.
impl Drop for LoadEpoch {
    fn drop(&mut self) {
        let Some(hub) = self.hub.upgrade() else {
            return;
        };
        #[cfg(test)]
        tests::pause_at("drop-epoch");
        let mut index = lock(&hub.sessions);
        if index
            .loads
            .get(&self.sid)
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            index.loads.remove(&self.sid);
        }
    }
}

#[derive(Default)]
struct SessionIndex {
    live: BTreeMap<String, Arc<Session>>,
    intents: HashMap<String, (SidIntent, Arc<()>)>,
    loads: HashMap<String, Weak<LoadEpoch>>,
    epoch: Arc<()>,
    // Unlike load tickets, directory snapshots survive reservation changes.
    live_epoch: Arc<()>,
}

impl SessionIndex {
    fn invalidate(&mut self, sid: &str) {
        self.loads.remove(sid);
        self.epoch = Arc::new(());
    }

    fn owns(&self, lease: &SidLease) -> bool {
        self.intents
            .get(&lease.sid)
            .is_some_and(|(kind, owner)| *kind == lease.kind && Arc::ptr_eq(owner, &lease.owner))
    }

    fn loadable(&self, id: &str, owner: Option<&SidLease>) -> Result<Option<Arc<Session>>, String> {
        if let Some(lease) = owner {
            if lease.sid != id || !self.owns(lease) {
                return Err(SESSION_BUSY.into());
            }
        } else if let Some((kind, _)) = self.intents.get(id) {
            return Err(if *kind == SidIntent::Delete {
                SESSION_DELETING
            } else {
                SESSION_BUSY
            }
            .into());
        }
        Ok(self.live.get(id).cloned())
    }

    fn insert(&mut self, s: Arc<Session>) -> Result<(), String> {
        if self.live.contains_key(&s.id) {
            return Err(SESSION_BUSY.into());
        }
        self.invalidate(&s.id);
        self.live_epoch = self.epoch.clone();
        self.live.insert(s.id.clone(), s);
        Ok(())
    }
}

impl Drop for SidLease {
    fn drop(&mut self) {
        let mut index = lock(&self.hub.sessions);
        if index.owns(self) {
            index.intents.remove(&self.sid);
            index.invalidate(&self.sid);
        }
    }
}

pub struct Hub {
    pub opts: HubOptions,
    pub store: Store,
    pub mcp: McpManager,
    sessions: Mutex<SessionIndex>,
    conns: Mutex<HashMap<u64, Arc<Conn>>>,
    next_conn: AtomicU64,
    next_run: AtomicU64,
    next_stamp: AtomicU64,
    pub shutdown: CancellationToken,
    pub(crate) preview_slots: Arc<Semaphore>,
    pub(crate) attach_slots: Arc<Semaphore>,
    pub(crate) read_slots: Arc<Semaphore>,
    #[cfg(test)]
    pub(crate) preview_gate: std::sync::OnceLock<(Notify, Notify)>,
    #[cfg(test)]
    pub(crate) attach_gate: std::sync::OnceLock<(u64, Notify, Notify)>,
    #[cfg(test)]
    pub(crate) w3_probe: std::sync::OnceLock<Arc<crate::ops::tests::Probe>>,
    dirty: Arc<Notify>,
    directory: Arc<tokio::sync::Mutex<Directory>>,
    idle: Mutex<IdleState>,
    pub(crate) peer_msgs: Mutex<HashMap<String, PeerRecord>>,
    pub(crate) files_cache: Mutex<HashMap<String, FileList>>,
    pub(crate) binaries_cache: Mutex<BinariesCache>,
    pub(crate) config_files_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) stash_lock: tokio::sync::Mutex<()>,
    /// Serializes queries to the lazy persistent shell completion coprocess.
    pub(crate) shell_completer: tokio::sync::Mutex<crate::shell_complete::ShellCompleter>,
    pub instance: Mutex<Option<InstanceInfo>>,
    pub update: Arc<crate::update::UpdateManager>,
    pub(crate) last_open: LastOpen,
}

impl Hub {
    pub fn new(opts: HubOptions) -> Arc<Hub> {
        if let Some(dir) = opts.config_dir.as_deref() {
            crate::subscription_store::cleanup(dir);
        }
        let update = Arc::new(crate::update::UpdateManager::new(
            opts.is_mock,
            opts.state_dir.clone(),
        ));
        let hub = Arc::new(Hub {
            store: Store::new(opts.data_dir.clone()),
            opts,
            mcp: McpManager::default(),
            sessions: Mutex::new(SessionIndex::default()),
            conns: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(1),
            next_run: AtomicU64::new(1),
            next_stamp: AtomicU64::new(1),
            shutdown: CancellationToken::new(),
            preview_slots: Arc::new(Semaphore::new(GLOBAL_PREVIEWS)),
            attach_slots: Arc::new(Semaphore::new(GLOBAL_ATTACHES)),
            read_slots: Arc::new(Semaphore::new(GLOBAL_READS)),
            #[cfg(test)]
            preview_gate: std::sync::OnceLock::new(),
            #[cfg(test)]
            attach_gate: std::sync::OnceLock::new(),
            #[cfg(test)]
            w3_probe: std::sync::OnceLock::new(),
            dirty: Arc::new(Notify::new()),
            directory: Arc::default(),
            idle: Mutex::new(IdleState::default()),
            peer_msgs: Mutex::new(HashMap::new()),
            files_cache: Mutex::new(HashMap::new()),
            binaries_cache: Mutex::new(None),
            config_files_lock: Arc::new(tokio::sync::Mutex::new(())),
            stash_lock: tokio::sync::Mutex::new(()),
            shell_completer: tokio::sync::Mutex::new(
                crate::shell_complete::ShellCompleter::default(),
            ),
            instance: Mutex::new(None),
            update,
            last_open: LastOpen::default(),
        });
        tokio::spawn(broadcaster(Arc::downgrade(&hub)));
        hub
    }

    /// The directory to use for a requested one: the sandbox in mock mode, else as requested.
    pub(crate) fn effective_cwd(&self, requested: &str) -> String {
        match &self.opts.sandbox_cwd {
            Some(dir) => dir.to_string_lossy().to_string(),
            None => requested.to_string(),
        }
    }

    pub(crate) fn try_load_config(&self, cwd: &Path) -> Result<Config, crate::api::ApiError> {
        let Some(dir) = self.opts.config_dir.as_deref() else {
            return Ok(self.load_config_locked(cwd));
        };
        use crate::api::ApiError;
        use crate::{config_files, subscription_store as store};
        use ref_proto::EditStatus;

        let unavailable = unsafe_layer;
        let home = config_files::effective_home(self);
        let guard = store::lock_read(dir)?;
        store::recover(&guard, home)?;
        let manifest = config_files::load_manifest(dir).map_err(|_| unavailable())?;
        // Match load_global_dir, not the editor selection. An explicit
        // active file replaces BOTH fallback layers.
        let layers = match manifest.active.as_ref() {
            Some(active) => vec![active.clone()],
            None => vec!["ref.json".to_owned(), "ref.jsonc".to_owned()],
        };
        // The injected loader has no discoverable environment. Do not add
        // host layers to mock, sandbox, or custom loader configurations.
        let production = self.opts.sandbox_cwd.is_none()
            && !self.opts.is_mock
            && Arc::ptr_eq(&self.opts.config_loader, &default_loader());
        let overrides = || -> Result<Vec<(PathBuf, PathBuf)>, ApiError> {
            if !production || manifest.subscriptions.is_empty() {
                return Ok(Vec::new());
            }
            let loader_home = dirs::home_dir();
            explicit_paths(loader_home.as_deref(), cwd, &|key| std::env::var(key).ok())
                .into_iter()
                .map(|path| {
                    let plain = plain_leaf(&path);
                    if plain {
                        plain_path(&path)?;
                    }
                    let path = std::path::absolute(path).map_err(|_| unavailable())?;
                    if plain != plain_leaf(&path) {
                        return Err(unavailable());
                    }
                    store::check_path(&path)?;
                    // Resolve existing aliases and ../ through verified parents
                    // only. Retain missing leaves for snapshot's volume checks.
                    match dunce::canonicalize(&path) {
                        Ok(real) => {
                            store::check_path(&real)?;
                            return Ok((path, real));
                        }
                        Err(e)
                            if e.kind() == std::io::ErrorKind::NotFound && !plain_leaf(&path) => {}
                        Err(_) => return Err(unavailable()),
                    }
                    let mut prefix = path.as_path();
                    let mut tail = Vec::new();
                    loop {
                        tail.push(prefix.file_name().ok_or_else(unavailable)?);
                        prefix = prefix.parent().ok_or_else(unavailable)?;
                        if let Ok(mut real) = dunce::canonicalize(prefix) {
                            real.extend(tail.into_iter().rev());
                            store::check_path(&real)?;
                            return Ok((path, real));
                        }
                    }
                })
                .collect()
        };
        let checked = |raw: &str| -> Result<store::Snapshot, ApiError> {
            let target =
                config_files::resolve_profile(dir, home, raw).map_err(|_| unavailable())?;
            if target.path != ref_config::resolve_profile_path(dir, home, raw) {
                return Err(unavailable());
            }
            store::check_path(&target.path)?;
            let real = dunce::canonicalize(&target.path).ok();
            let mut binding = None;
            for spec in &manifest.subscriptions {
                let Ok(other) = config_files::resolve_profile(dir, home, &spec.file) else {
                    continue;
                };
                if other.path == target.path
                    || (real.is_some()
                        && store::check_path(&other.path).is_ok()
                        && dunce::canonicalize(&other.path).ok() == real)
                {
                    if binding.is_some() {
                        return Err(unavailable());
                    }
                    binding = Some(spec.file.as_str());
                }
            }
            let snap = store::snapshot(&guard, home, binding.unwrap_or(raw))?;
            if snap.manifest != manifest || snap.spec.is_some() != binding.is_some() {
                return Err(unavailable());
            }
            match snap.status {
                None
                | Some(EditStatus::Ready | EditStatus::Conflict | EditStatus::TrustRequired) => {}
                Some(EditStatus::BaselineMissing) => {
                    // Legacy data is usable only if migration's exact digest,
                    // schema, size and object checks all succeed.
                    store::migrate(&snap)?;
                }
                _ => return Err(unavailable()),
            }
            Ok(snap)
        };
        let verify = |sources: &[(PathBuf, PathBuf)]| -> Result<_, ApiError> {
            let mut profiles = layers
                .iter()
                .map(|name| checked(name))
                .collect::<Result<Vec<_>, _>>()?;
            let mut local = Vec::new();
            for (index, (requested, real)) in sources.iter().enumerate() {
                if plain_leaf(requested) && plain_leaf(real) {
                    local.push((
                        index,
                        independent_override(dir, home, &manifest, requested, real)?,
                    ));
                } else {
                    profiles.push(checked(real.to_str().ok_or_else(unavailable)?)?);
                }
            }
            Ok((profiles, local))
        };
        let explicit = overrides()?;
        let (before, local) = verify(&explicit)?;
        guard.finish_read()?;
        let config = self.load_config_locked(cwd);
        let current = overrides()?;
        if current.len() != explicit.len()
            || current.iter().zip(&explicit).any(|((a, b), (c, d))| {
                a.as_os_str() != c.as_os_str() || b.as_os_str() != d.as_os_str()
            })
        {
            return Err(unavailable());
        }
        let (after, fresh) = verify(&current)?;
        if before.len() != after.len()
            || local.len() != fresh.len()
            || !before.iter().zip(&after).all(|(a, b)| a.same_target(b))
        {
            return Err(unavailable());
        }
        for ((index, prior), (now, next)) in local.iter().zip(&fresh) {
            if index != now {
                return Err(unavailable());
            }
            prior.verify(next)?;
        }
        guard.finish_read()?;
        Ok(config)
    }

    /// Call only under the read barrier, or for a verified local-only view.
    pub(crate) fn load_config_locked(&self, cwd: &Path) -> Config {
        let mut config = (self.opts.config_loader)(cwd);
        if !config.warnings.is_empty()
            && self
                .opts
                .config_dir
                .as_deref()
                .is_some_and(crate::subscription_store::sensitive_warnings)
        {
            config.warnings = vec!["Configuration warnings were redacted for privacy.".into()];
        }
        config
    }

    pub(crate) fn next_run_id(&self) -> u64 {
        self.next_run.fetch_add(1, Ordering::Relaxed)
    }

    /// A number larger than every earlier one: orders connection and focus times.
    pub(crate) fn next_stamp(&self) -> u64 {
        self.next_stamp.fetch_add(1, Ordering::Relaxed)
    }

    // ----- sessions -----

    pub fn session(&self, id: &str) -> Option<Arc<Session>> {
        lock(&self.sessions).live.get(id).cloned()
    }

    pub fn sessions(&self) -> Vec<Arc<Session>> {
        lock(&self.sessions).live.values().cloned().collect()
    }

    /// Take before the first live lookup, not after reading the database.
    #[cfg(test)]
    pub(crate) fn load_epoch(&self) -> Arc<()> {
        lock(&self.sessions).epoch.clone()
    }

    pub(crate) fn load_ticket(self: &Arc<Self>, sid: &str) -> Result<LoadTicket, String> {
        if !crate::store::valid_id(sid) {
            return Err(LOAD_UNAVAILABLE.into());
        }
        let mut index = lock(&self.sessions);
        let epoch = index
            .loads
            .get(sid)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let epoch = Arc::new(LoadEpoch {
                    hub: Arc::downgrade(self),
                    sid: sid.into(),
                });
                index.loads.insert(sid.into(), Arc::downgrade(&epoch));
                epoch
            });
        Ok(LoadTicket { epoch })
    }

    pub(crate) fn loadable_for(
        &self,
        id: &str,
        owner: Option<&SidLease>,
    ) -> Result<Option<Arc<Session>>, String> {
        lock(&self.sessions).loadable(id, owner)
    }

    pub(crate) fn loadable_session(&self, id: &str) -> Result<Option<Arc<Session>>, String> {
        self.loadable_for(id, None)
    }

    /// Caller holds the private candidate lock through initialization. Only
    /// ordinary contenders may take somebody else's installed winner.
    pub(crate) fn install_for(
        &self,
        s: Arc<Session>,
        ticket: &LoadTicket,
        owner: Option<&SidLease>,
    ) -> Result<Arc<Session>, String> {
        self.install_checked(s, ticket, owner, None)
    }

    pub(crate) fn install_checked(
        &self,
        s: Arc<Session>,
        ticket: &LoadTicket,
        owner: Option<&SidLease>,
        kill: Option<&CancellationToken>,
    ) -> Result<Arc<Session>, String> {
        let mut index = lock(&self.sessions);
        if ticket.epoch.sid != s.id || !std::ptr::eq(ticket.epoch.hub.as_ptr(), self) {
            return Err(SESSION_BUSY.into());
        }
        let live = index.loadable(&s.id, owner)?;
        if let Some(lease) = owner {
            if lease.kind != SidIntent::Restore
                || !lease.vacant
                || live.is_some()
                || lease.installed.load(Ordering::Relaxed)
            {
                return Err(SESSION_BUSY.into());
            }
        } else if let Some(winner) = live {
            if let Some(kill) = kill
                && (kill.is_cancelled() || self.shutdown.is_cancelled())
            {
                return Err("Connection closed.".into());
            }
            return Ok(winner);
        }
        // Don't upgrade another generation here: its last drop takes this same lock.
        if !index
            .loads
            .get(&s.id)
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(&ticket.epoch)))
        {
            return Err(SESSION_BUSY.into());
        }
        // Attach commit point: once accepted here, finish shared initialization
        // even if the initiating connection subsequently disappears.
        if let Some(kill) = kill
            && (kill.is_cancelled() || self.shutdown.is_cancelled())
        {
            return Err("Connection closed.".into());
        }
        index.insert(s.clone())?;
        if let Some(lease) = owner {
            lease.installed.store(true, Ordering::Relaxed);
        }
        Ok(s)
    }

    pub(crate) fn install_loaded(
        &self,
        s: Arc<Session>,
        ticket: &LoadTicket,
    ) -> Result<Arc<Session>, String> {
        self.install_for(s, ticket, None)
    }

    pub(crate) fn begin_sid(
        self: &Arc<Self>,
        sid: &str,
        kind: SidIntent,
    ) -> Result<SidLease, String> {
        if !crate::store::valid_id(sid) {
            return Err(if kind == SidIntent::Delete {
                "Session deletion could not be confirmed."
            } else {
                "Invalid session id"
            }
            .into());
        }
        let mut index = lock(&self.sessions);
        let vacant = index.loadable(sid, None)?.is_none();
        if (kind == SidIntent::Pin && !vacant) || (kind == SidIntent::Close && vacant) {
            return Err(SESSION_BUSY.into());
        }
        let owner = Arc::new(());
        index.intents.insert(sid.into(), (kind, owner.clone()));
        index.invalidate(sid);
        Ok(SidLease {
            hub: self.clone(),
            sid: sid.into(),
            kind,
            owner,
            vacant,
            installed: AtomicBool::new(false),
        })
    }

    pub(crate) fn owns_sid(&self, owner: &SidLease) -> bool {
        std::ptr::eq(self, &*owner.hub) && lock(&self.sessions).owns(owner)
    }

    pub(crate) fn begin_delete(self: &Arc<Self>, sid: &str) -> Result<DeleteLease, String> {
        self.begin_sid(sid, SidIntent::Delete)
    }

    pub(crate) fn insert_fresh(&self, s: Arc<Session>) -> Result<(), String> {
        {
            let mut index = lock(&self.sessions);
            index.loadable(&s.id, None)?;
            index.insert(s)?;
        }
        self.session_installed();
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn insert_session(&self, s: Arc<Session>) {
        assert!(self.insert_fresh(s).is_ok());
    }

    pub(crate) fn session_installed(&self) {
        #[cfg(test)]
        if let Some(p) = self.w3_probe.get() {
            p.hit(crate::ops::tests::Point::Notified);
        }
        self.mark_dirty();
        self.last_open.dismiss(self);
    }

    fn clear_subscriptions(&self, id: &str) {
        for c in self.conns() {
            let mut st = c.lock();
            st.fg.remove(id);
            st.watch.remove(id);
        }
    }

    fn unlink_if_current(&self, s: &Arc<Session>) -> Option<Arc<Session>> {
        let removed = {
            let mut index = lock(&self.sessions);
            if !Arc::ptr_eq(index.live.get(&s.id)?, s) {
                return None;
            }
            let removed = index.live.remove(&s.id);
            index.invalidate(&s.id);
            index.live_epoch = index.epoch.clone();
            removed
        };
        #[cfg(test)]
        tests::pause_at("unlinked");
        self.mark_dirty();
        removed
    }

    /// Hold the retiring session lock and reservation until its bits have
    /// been erased. Once unlinked there must never be another sid-only sweep.
    pub(crate) fn retire_locked(
        &self,
        s: &Arc<Session>,
        owner: &Arc<SidLease>,
        batch: &mut CloseBatch<'_>,
    ) -> Result<(), String> {
        let retires_session = match owner.kind {
            SidIntent::Close | SidIntent::Delete => true,
            #[cfg(test)]
            SidIntent::Stash => true,
            SidIntent::Pin | SidIntent::Restore => false,
        };
        if !retires_session
            || !self
                .loadable_for(&s.id, Some(owner))?
                .is_some_and(|now| Arc::ptr_eq(&now, s))
        {
            return Err(SESSION_BUSY.into());
        }
        let targets = self
            .conns()
            .iter()
            .filter(|c| c.lock().subscribed_to(&s.id))
            .map(Arc::downgrade)
            .collect();
        #[cfg(test)]
        tests::pause_at("retiring");
        self.clear_subscriptions(&s.id);
        self.unlink_if_current(s).ok_or(SESSION_BUSY)?;
        batch.closed.push((owner.clone(), targets));
        Ok(())
    }

    /// Exclusive host unload only. Caller may already hold the session lock.
    pub fn remove_session(&self, id: &str) -> Option<Arc<Session>> {
        let s = self.session(id)?;
        self.clear_subscriptions(id);
        self.unlink_if_current(&s)
    }

    pub(crate) async fn directory_guard(&self) -> impl Drop + '_ {
        self.directory.lock().await
    }

    pub(crate) fn send_initial_directory(&self, conn: &Conn) {
        let Ok(_directory) = self.directory.try_lock() else {
            // Even a batch with no retirements must eventually deliver the first list.
            self.mark_dirty();
            return;
        };
        // A broadcast since Hello may already have delivered it.
        if std::mem::take(&mut conn.lock().initial_directory_pending) {
            conn.send(ServerFrame::Sessions {
                sessions: self.infos(),
            });
        }
    }

    pub(crate) async fn close_batch(&self) -> CloseBatch<'_> {
        CloseBatch {
            hub: self,
            directory: self.directory.lock().await,
            closed: Vec::new(),
        }
    }

    pub fn infos(&self) -> Vec<SessionInfo> {
        let mut v: Vec<SessionInfo> = self.sessions().iter().map(|s| s.info()).collect();
        v.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        v
    }

    /// Whether a live session (other than `except`) has this exact name.
    pub(crate) fn name_taken(&self, name: &str, except: Option<&str>) -> bool {
        self.sessions()
            .iter()
            .any(|s| Some(s.id.as_str()) != except && s.lock().info.name == name)
    }

    // ----- events -----

    /// Route a session event to subscribed connections. Call while holding the session lock
    /// so that snapshots taken in `Attach` are consistent with the event stream.
    /// Emits `message` as a `SessionEvent::Message` of the session.
    pub fn emit_message(&self, session_id: &str, message: &Message) {
        let message = message.clone();
        self.emit(session_id, SessionEvent::Message { message });
    }

    /// For producers not already holding the source lock. Keep that lock
    /// through routing and the last enqueue, including cancellation events.
    pub(crate) fn emit_from(&self, s: &Arc<Session>, event: SessionEvent) {
        let st = s.lock();
        if !st.closed && crate::ops::registered(self, s) {
            self.emit(&s.id, event);
        }
    }

    pub fn emit(&self, sid: &str, mut event: SessionEvent) {
        // Frontends get image stubs (see `ImageData`).
        match &mut event {
            SessionEvent::Message { message } => message.strip_image_data(),
            SessionEvent::Part {
                message_id,
                index,
                part,
            } => part.strip_image_data(message_id, *index),
            SessionEvent::Reset { messages, .. } | SessionEvent::Queue { messages } => {
                messages.iter_mut().for_each(Message::strip_image_data)
            }
            _ => {}
        }
        let conns = self.conns();
        let frame = ServerFrame::Event {
            session_id: sid.to_string(),
            event,
        };
        let targets: Vec<&Arc<Conn>> = conns
            .iter()
            .filter(|c| {
                let st = c.lock();
                !c.kill.is_cancelled() && st.subscribed_to(sid)
            })
            .collect();
        // Clone the frame for every connection but the last, which takes it.
        if let Some((last, rest)) = targets.split_last() {
            for c in rest {
                c.send(frame.clone());
            }
            last.send(frame);
        }
    }

    /// Emit an `Info` event and schedule a session-list broadcast.
    pub(crate) fn emit_info(&self, st: &SessionState) {
        self.emit_info_only(st);
        self.mark_dirty();
    }

    /// Emit an `Info` event to subscribers without scheduling a directory broadcast.
    pub(crate) fn emit_info_only(&self, st: &SessionState) {
        self.emit(
            &st.info.id,
            SessionEvent::Info {
                info: st.info.clone(),
            },
        );
    }

    pub fn set_status(&self, st: &mut SessionState, status: SessionStatus) {
        if st.info.status != status {
            st.info.status = status;
            self.emit_info(st);
        }
    }

    fn mark_dirty(&self) {
        self.dirty.notify_one();
    }

    pub fn toast(&self, level: ref_proto::ToastLevel, text: impl Into<String>) {
        let text = text.into();
        for c in self.conns() {
            if c.lock().receives_broadcasts() {
                c.send(ServerFrame::Toast {
                    level,
                    text: text.clone(),
                });
            }
        }
    }

    pub(crate) fn broadcast_config_changed(&self, warnings: Vec<String>) {
        for c in self.conns() {
            if c.lock().receives_broadcasts() {
                c.send(ServerFrame::ConfigChanged {
                    warnings: warnings.clone(),
                });
            }
        }
    }

    pub(crate) fn broadcast_groups_changed(&self, groups: Vec<ref_proto::StashGroup>) {
        for c in self.conns() {
            if c.lock().receives_broadcasts() {
                c.send(ServerFrame::GroupsChanged {
                    groups: groups.clone(),
                });
            }
        }
    }

    pub fn broadcast_history_changed(&self, change: Option<HistoryChange>, total: Option<usize>) {
        for c in self.conns() {
            if c.lock().receives_broadcasts() {
                c.send(ServerFrame::HistoryChanged {
                    change: change.clone(),
                    total,
                });
            }
        }
    }

    pub(crate) fn broadcast_restore_offer(
        &self,
        offer: Option<RestoreOffer>,
        restored_ids: Vec<String>,
    ) {
        for c in self.conns() {
            if c.lock().receives_broadcasts() {
                c.send(ServerFrame::RestoreOffer {
                    offer: offer.clone(),
                    restored_ids: restored_ids.clone(),
                });
            }
        }
    }

    pub fn broadcast_update_status(&self, status: &ref_proto::UpdateStatusInfo) {
        self.update.notify_status(status);
        for c in self.conns() {
            let is_local = {
                let st = c.lock();
                if !st.receives_broadcasts() {
                    continue;
                }
                st.is_local
            };
            c.send(ServerFrame::UpdateStatus {
                status: crate::update::status_for_connection(status, is_local),
            });
        }
    }

    pub fn broadcast_update_applying(
        &self,
        from_version: String,
        to_version: String,
        relaunch: bool,
    ) {
        for c in self.conns() {
            if c.lock().receives_broadcasts() {
                c.send(ServerFrame::UpdateApplying {
                    from_version: from_version.clone(),
                    to_version: to_version.clone(),
                    relaunch,
                });
            }
        }
    }
    // ----- connections -----

    pub(crate) fn conns(&self) -> Vec<Arc<Conn>> {
        lock(&self.conns).values().cloned().collect()
    }

    pub fn add_conn(&self) -> Arc<Conn> {
        let id = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let c = Arc::new(Conn {
            id,
            out: OutQueue::default(),
            st: Mutex::new(ConnState {
                focus_stamp: self.next_stamp(),
                ..ConnState::default()
            }),
            kill: CancellationToken::new(),
            preview_slots: Arc::new(Semaphore::new(CONNECTION_PREVIEWS)),
            attach_slots: Arc::new(Semaphore::new(CONNECTION_ATTACHES)),
            read_slots: Arc::new(Semaphore::new(CONNECTION_READS)),
        });
        lock(&self.conns).insert(id, c.clone());
        c
    }

    fn frontend_count(&self) -> usize {
        self.conns().iter().filter(|c| c.lock().frontend).count()
    }

    /// Called after a connection completed Hello.
    pub fn frontend_joined(&self) {
        let mut idle = lock(&self.idle);
        idle.ever = true;
        idle.generation += 1;
    }

    pub(crate) fn detach_bound(&self, c: &Conn, s: &Arc<Session>) {
        let mut st = s.lock();
        if !self.session(&s.id).is_some_and(|now| Arc::ptr_eq(&now, s)) {
            return;
        }
        let was_fg = {
            let mut state = c.lock();
            state.pending_attach.remove(&s.id);
            state.watch.remove(&s.id);
            state.fg.remove(&s.id)
        };
        if was_fg {
            st.info.attached = st.info.attached.saturating_sub(1);
            // A failed final save restores the draft and publishes the correction.
            if !st.closed {
                self.emit_info_only(&st);
            }
        }
    }

    pub fn remove_conn(self: &Arc<Self>, id: u64) {
        let Some(c) = lock(&self.conns).get(&id).cloned() else {
            return;
        };
        // Retirement must still see this connection until every bit has been
        // settled. The snapshot is a work list, not proof of a debit.
        c.kill.cancel();
        let fg: Vec<_> = {
            let mut state = c.lock();
            state.pending_attach.clear();
            state.fg.iter().cloned().collect()
        };
        #[cfg(test)]
        tests::pause_at("disconnect");
        for sid in fg {
            if let Some(s) = self.session(&sid) {
                self.detach_bound(&c, &s);
            }
        }
        let was_frontend = {
            let mut state = c.lock();
            state.pending_attach.clear();
            state.fg.clear();
            state.watch.clear();
            state.frontend
        };
        {
            let mut conns = lock(&self.conns);
            if !conns.get(&id).is_some_and(|now| Arc::ptr_eq(&c, now)) {
                return;
            }
            conns.remove(&id);
        }
        if was_frontend {
            self.check_idle();
        }
    }

    fn check_idle(self: &Arc<Self>) {
        let count = self.frontend_count();
        let mut idle = lock(&self.idle);
        match idle_action(self.opts.idle_timeout, idle.ever, count) {
            IdleAction::Nothing => {}
            IdleAction::ShutdownNow => {
                tracing::info!("last frontend left; idle timeout 0 => shutting down");
                self.shutdown.cancel();
            }
            IdleAction::ShutdownAfter(secs) => {
                idle.generation += 1;
                let generation = idle.generation;
                let hub = Arc::downgrade(self);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(secs)).await;
                    let Some(hub) = hub.upgrade() else { return };
                    let still = lock(&hub.idle).generation == generation;
                    if still && hub.frontend_count() == 0 {
                        tracing::info!("idle timeout reached; shutting down");
                        hub.shutdown.cancel();
                    }
                });
            }
        }
    }
}

#[derive(Default)]
struct Directory {
    last: Option<(Arc<()>, Vec<SessionInfo>)>,
}

impl Directory {
    fn publish(&mut self, hub: &Hub) {
        // Sample the generation first: a concurrent install must not hide a later removal.
        let epoch = lock(&hub.sessions).live_epoch.clone();
        let sessions = hub.infos();
        let unchanged = self.last.as_ref().is_some_and(|(previous, infos)| {
            Arc::ptr_eq(previous, &epoch) && directory_same(infos, &sessions)
        });
        for c in hub.conns() {
            let mut st = c.lock();
            if !st.hello || (unchanged && !st.initial_directory_pending) {
                continue;
            }
            st.initial_directory_pending = false;
            drop(st);
            c.send(ServerFrame::Sessions {
                sessions: sessions.clone(),
            });
        }
        self.last = Some((epoch, sessions));
    }
}

fn session_info_same_ignoring_attached(a: &SessionInfo, b: &SessionInfo) -> bool {
    if a.attached == b.attached {
        return a == b;
    }
    let mut b_norm = b.clone();
    b_norm.attached = a.attached;
    a == &b_norm
}

fn directory_same(a: &[SessionInfo], b: &[SessionInfo]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| session_info_same_ignoring_attached(x, y))
}

/// Hold the directory across retirements, not the individual session locks.
/// Keep each sid reserved until its original subscribers have been notified.
pub(crate) struct CloseBatch<'a> {
    hub: &'a Hub,
    directory: tokio::sync::MutexGuard<'a, Directory>,
    closed: Vec<(Arc<SidLease>, Vec<Weak<Conn>>)>,
}

impl Drop for CloseBatch<'_> {
    fn drop(&mut self) {
        // A later member or group write can fail after an irrevocable unlink.
        if self.closed.is_empty() {
            return;
        }
        self.directory.publish(self.hub);
        for (owner, targets) in &self.closed {
            for c in targets.iter().filter_map(Weak::upgrade) {
                c.send(ServerFrame::Event {
                    session_id: owner.sid.clone(),
                    event: SessionEvent::Closed,
                });
            }
        }
    }
}

/// Debounced `Sessions` broadcast.
async fn broadcaster(hub: Weak<Hub>) {
    loop {
        let (dirty, shutdown, directory) = {
            let Some(h) = hub.upgrade() else { return };
            (h.dirty.clone(), h.shutdown.clone(), h.directory.clone())
        };
        // Never retain the Hub (and its Store sender) across a wait, including
        // a directory freeze. The last owner may be waiting for store exit.
        tokio::select! {
            _ = dirty.notified() => {}
            _ = shutdown.cancelled() => return,
        }
        tokio::time::sleep(SESSIONS_DEBOUNCE).await;
        let mut directory = directory.lock().await;
        let Some(h) = hub.upgrade() else { return };
        // Attaching again in the foreground can change only `viewed`.
        h.last_open.observe(&h);
        directory.publish(&h);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::mpsc;

    type Gate = (&'static str, mpsc::SyncSender<()>, mpsc::Receiver<()>);
    thread_local! {
        static GATE: std::cell::RefCell<Option<Gate>> = const { std::cell::RefCell::new(None) };
    }

    pub(crate) fn pause_at(point: &'static str) {
        if GATE.with(|g| g.borrow().as_ref().is_some_and(|g| g.0 == point)) {
            let (_, hit, release) = GATE.take().expect("gate missing");
            assert!(hit.send(()).is_ok());
            assert!(
                release.recv_timeout(crate::ops::SESSION_STOP_WAIT).is_ok(),
                "gate release"
            );
        }
    }

    pub(crate) struct Paused<T> {
        release: mpsc::SyncSender<()>,
        worker: Option<std::thread::JoinHandle<T>>,
    }

    impl<T> Paused<T> {
        pub(crate) fn finish(mut self) -> T {
            assert!(self.release.send(()).is_ok());
            self.worker
                .take()
                .expect("worker")
                .join()
                .unwrap_or_else(|_| panic!("worker failed"))
        }
    }

    impl<T> Drop for Paused<T> {
        fn drop(&mut self) {
            if let Some(worker) = self.worker.take() {
                let _ = self.release.try_send(());
                let _ = worker.join();
            }
        }
    }

    pub(crate) fn paused<T: Send + 'static>(
        point: &'static str,
        work: impl std::future::Future<Output = T> + Send + 'static,
    ) -> Paused<T> {
        let (hit, ready) = mpsc::sync_channel(1);
        let (release, wait) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            GATE.set(Some((point, hit, wait)));
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap_or_else(|_| panic!("runtime"))
                .block_on(work)
        });
        let guard = Paused {
            release,
            worker: Some(worker),
        };
        assert!(
            ready.recv_timeout(crate::ops::SESSION_STOP_WAIT).is_ok(),
            "gate hit"
        );
        guard
    }

    // Snapshot only at pinned waits, before any install can invalidate this key.
    pub(crate) fn load_refs(hub: &Hub, sid: &str) -> Option<usize> {
        lock(&hub.sessions).loads.get(sid).map(Weak::strong_count)
    }

    fn ticket(hub: &Arc<Hub>, id: &str) -> LoadTicket {
        hub.load_ticket(id).unwrap_or_else(|_| panic!("ticket"))
    }

    #[tokio::test]
    async fn cancelled_install_cannot_take_existing_winner() {
        let (hub, x) = crate::ops::tests::fixture(false).await;
        let t = ticket(&hub, &x.id);
        let kill = CancellationToken::new();
        kill.cancel();
        let late = Session::new(x.info(), vec![], Default::default(), false, false);
        assert!(
            hub.install_checked(late.clone(), &t, None, Some(&kill))
                .is_err_and(|e| e == "Connection closed.")
        );
        assert!(
            hub.install_loaded(late, &t)
                .is_ok_and(|s| Arc::ptr_eq(&s, &x))
        );
    }

    #[tokio::test]
    async fn dying_load_epoch_cannot_remove_racing_ticket() {
        let (hub, x) = crate::ops::tests::fixture(false).await;
        hub.remove_session(&x.id);
        let old = ticket(&hub, &x.id);
        let dropping = paused("drop-epoch", async move {
            drop(old);
        });
        let next = ticket(&hub, &x.id);
        dropping.finish();
        let again = ticket(&hub, &x.id);
        assert!(Arc::ptr_eq(&next.epoch, &again.epoch));
        drop(again);
        assert!(hub.install_loaded(x, &next).is_ok());
    }

    #[tokio::test]
    async fn concurrent_ticket_drops_reclaim_key() {
        let (hub, _) = crate::ops::tests::fixture(false).await;
        let a = ticket(&hub, "race");
        let b = ticket(&hub, "race");
        assert!(Arc::ptr_eq(&a.epoch, &b.epoch));
        let (tx, rx) = mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            assert!(rx.recv_timeout(crate::ops::SESSION_STOP_WAIT).is_ok());
            drop(a);
        });
        assert!(tx.send(()).is_ok());
        drop(b);
        assert!(thread.join().is_ok());
        assert!(lock(&hub.sessions).loads.is_empty());
    }

    #[tokio::test]
    async fn invalid_sid_never_reserves() {
        use crate::ops::tests::{Point, Probe};
        let (hub, _) = crate::ops::tests::fixture(false).await;
        let p = Probe::install(&hub, None);
        let epoch = hub.load_epoch();
        for sid in [
            "",
            " ",
            "a/b",
            "a@b",
            "汉",
            &"a".repeat(129),
            &"a".repeat(65536),
        ] {
            assert!(hub.load_ticket(sid).is_err_and(|e| e == LOAD_UNAVAILABLE));
            assert!(
                crate::ops::get_or_load(&hub, sid)
                    .await
                    .is_err_and(|e| e == "Session not found or history unavailable.")
            );
            for kind in [
                SidIntent::Close,
                SidIntent::Pin,
                SidIntent::Delete,
                SidIntent::Stash,
                SidIntent::Restore,
            ] {
                assert!(hub.begin_sid(sid, kind).is_err());
            }
            assert!(Arc::ptr_eq(&epoch, &hub.load_epoch()));
            let index = lock(&hub.sessions);
            assert!(index.loads.is_empty() && index.intents.is_empty());
        }
        assert_eq!(p.count(Point::DbResult), 0);
        for sid in ["x", &"A0_-".repeat(32)] {
            assert!(hub.begin_delete(sid).is_ok());
            assert!(crate::ops::get_or_load(&hub, sid).await.is_err());
        }
        assert_eq!(p.count(Point::DbResult), 2);
    }

    #[tokio::test]
    async fn last_load_ticket_reclaims_without_next() {
        let (hub, _) = crate::ops::tests::fixture(false).await;
        let ids: Vec<_> = (0..32).map(|i| format!("missing-{i}")).collect();
        let tickets: Vec<_> = ids.iter().map(|id| ticket(&hub, id)).collect();
        assert_eq!(lock(&hub.sessions).loads.len(), ids.len());
        for id in &ids {
            assert!(crate::ops::get_or_load(&hub, id).await.is_err());
        }
        assert_eq!(lock(&hub.sessions).loads.len(), ids.len());
        let epoch = hub.load_epoch();
        drop(tickets);
        assert!(lock(&hub.sessions).loads.is_empty());
        assert!(Arc::ptr_eq(&epoch, &hub.load_epoch()));
    }

    #[tokio::test]
    async fn stale_load_drop_cannot_remove_successor() {
        let (hub, s) = crate::ops::tests::fixture(false).await;
        for kind in [
            SidIntent::Pin,
            SidIntent::Delete,
            SidIntent::Stash,
            SidIntent::Restore,
        ] {
            let mut info = s.info();
            info.id = "replacement".into();
            let candidate = Session::new(info, vec![], Default::default(), false, false);
            let old = ticket(&hub, &candidate.id);
            drop(
                hub.begin_sid(&candidate.id, kind)
                    .unwrap_or_else(|_| panic!("reserve")),
            );
            let fresh = ticket(&hub, &candidate.id);
            let peer = ticket(&hub, &candidate.id);
            drop((old, peer));
            assert!(hub.install_loaded(candidate.clone(), &fresh).is_ok());
            assert!(hub.remove_session(&candidate.id).is_some());
        }
    }

    #[tokio::test]
    async fn distinct_load_tickets_do_not_cross() {
        let (hub, s) = crate::ops::tests::fixture(false).await;
        let candidate = |id: &str| {
            let mut info = s.info();
            info.id = id.into();
            Session::new(info, vec![], Default::default(), false, false)
        };
        let (x, y) = (candidate("x"), candidate("y"));
        let tx = ticket(&hub, &x.id);
        let ty = ticket(&hub, &y.id);
        assert!(hub.install_loaded(x, &tx).is_ok());
        assert!(hub.install_loaded(y, &ty).is_ok());
        let (other, _) = crate::ops::tests::fixture(false).await;
        assert!(
            hub.install_loaded(candidate("x"), &ticket(&other, "x"))
                .is_err()
        );
        for kind in [
            SidIntent::Pin,
            SidIntent::Delete,
            SidIntent::Stash,
            SidIntent::Restore,
        ] {
            let z = candidate("z");
            let before = ticket(&hub, "z");
            let lease = hub
                .begin_sid("z", kind)
                .unwrap_or_else(|_| panic!("reserve"));
            let during = ticket(&hub, "z");
            assert!(hub.owns_sid(&lease) && !other.owns_sid(&lease));
            assert!(hub.loadable_for("x", Some(&lease)).is_err());
            assert!(other.loadable_for("z", Some(&lease)).is_err());
            assert!(hub.install_loaded(z.clone(), &during).is_err());
            assert!(hub.install_for(z.clone(), &before, Some(&lease)).is_err());
            assert!(hub.install_for(z.clone(), &tx, Some(&lease)).is_err());
            if kind == SidIntent::Restore {
                assert!(hub.install_for(z.clone(), &during, Some(&lease)).is_ok());
                assert!(hub.remove_session("z").is_some());
                let again = ticket(&hub, "z");
                assert!(hub.install_for(z.clone(), &again, Some(&lease)).is_err());
            } else {
                assert!(hub.install_for(z.clone(), &during, Some(&lease)).is_err());
            }
            drop(lease);
            assert!(hub.install_loaded(z.clone(), &before).is_err());
            assert!(hub.install_loaded(z, &during).is_err());
        }
        drop(ticket(&hub, "expired"));
        assert!(!lock(&hub.sessions).loads.contains_key("expired"));
        let _next = ticket(&hub, "next");
        assert!(!lock(&hub.sessions).loads.contains_key("expired"));
    }

    #[test]
    fn explicit_loader_paths_follow_load_in() {
        let home = Path::new("fixture-home");
        let cwd = Path::new("fixture-work");
        let env = |key: &str| match key {
            "OPENCODE_CONFIG" => Some("~/team.json".into()),
            "REF_CONFIG" => Some(" ref.json ".into()),
            _ => None,
        };
        assert_eq!(
            explicit_paths(Some(home), cwd, &env),
            [home.join("team.json"), cwd.join(" ref.json ")]
        );
        assert_eq!(explicit_paths(None, cwd, &env)[0], cwd.join("~/team.json"));
        let env = |key: &str| Some(if key == "REF_CONFIG" { "~" } else { "  " }.to_owned());
        assert_eq!(explicit_paths(Some(home), cwd, &env), [home.to_owned()]);
        let injected: ConfigLoader = Arc::new(Config::load);
        assert!(!Arc::ptr_eq(&injected, &default_loader()));
        assert!(Arc::ptr_eq(&default_loader(), &default_loader()));

        let root = dunce::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("ref-explicit-{}", crate::util::random_hex(12)));
        let dir = root.join("cfg");
        let work = root.join("work");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let path = work.join("override");
        let bytes = br#"{"model":"p/b"}"#;
        let mut manifest = ref_config::parse_profiles_manifest(
            r#"{"subscriptions":[{"file":"ref.jsonc","url":"https://example.invalid"}]}"#,
        )
        .unwrap();
        let binding = dir.join("ref.jsonc");
        std::fs::write(&binding, bytes).unwrap();
        let inspect = |manifest: &ref_config::ProfileManifest| {
            independent_override(&dir, None, manifest, &path, &path)
        };
        assert!(inspect(&manifest).is_err());
        std::fs::write(&path, bytes).unwrap();
        let before = inspect(&manifest).unwrap();
        let config = ref_config::load_in(None, &[], Some(&work), &work, &|name| {
            (name == "REF_CONFIG").then(|| "override".to_owned())
        });
        assert_eq!(config.model.unwrap().model, "b");
        before.verify(&inspect(&manifest).unwrap()).unwrap();
        std::fs::rename(&path, work.join("old")).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let replaced = inspect(&manifest).unwrap();
        assert_eq!(before.digest, replaced.digest);
        assert_ne!(before.id, replaced.id);
        assert_eq!(before.verify(&replaced).unwrap_err(), unsafe_layer());
        drop(before);
        std::fs::write(&path, br#"{"model":"p/c"}"#).unwrap();
        let changed = inspect(&manifest).unwrap();
        assert_eq!(changed.id, replaced.id);
        assert_ne!(changed.digest, replaced.digest);
        assert!(replaced.verify(&changed).is_err());
        drop((replaced, changed));
        let lock = work.join(".ref-subscriptions.lock");
        std::fs::write(&lock, b"").unwrap();
        assert!(inspect(&manifest).is_err());
        std::fs::remove_file(lock).unwrap();
        for name in [
            "override.",
            "override ",
            "x:stream",
            "bad\nname",
            "x~1",
            "../override",
            "profiles.json/override",
            ".ref-subscriptions.tmp/override",
        ] {
            assert!(plain_path(&work.join(name)).is_err());
        }
        manifest
            .subscriptions
            .push(manifest.subscriptions[0].clone());
        assert!(inspect(&manifest).is_err());
        manifest.subscriptions.pop();
        std::fs::remove_file(binding).unwrap();
        assert!(inspect(&manifest).is_ok());
        manifest.subscriptions[0].file = "missing-parent/profile.json".into();
        assert!(inspect(&manifest).is_err());
        manifest.subscriptions[0].file = "override".into();
        assert!(inspect(&manifest).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn idle_logic() {
        assert_eq!(idle_action(0, false, 0), IdleAction::Nothing);
        assert_eq!(idle_action(0, true, 0), IdleAction::ShutdownNow);
        assert_eq!(idle_action(0, true, 1), IdleAction::Nothing);
        assert_eq!(idle_action(-1, true, 0), IdleAction::Nothing);
        assert_eq!(idle_action(30, true, 0), IdleAction::ShutdownAfter(30));
        assert_eq!(idle_action(30, false, 0), IdleAction::Nothing);
    }

    #[test]
    fn attach_is_a_fifo_boundary() {
        let q = OutQueue::default();
        let local = Arc::new(Semaphore::new(1));
        let global = Arc::new(Semaphore::new(4));
        let attach = || {
            let fixture: serde_json::Value =
                serde_json::from_str(include_str!("../../proto/fixtures/session_event/info.json"))
                    .unwrap_or_else(|_| panic!("fixture"));
            let info =
                serde_json::from_value(fixture["info"].clone()).unwrap_or_else(|_| panic!("info"));
            let snapshot = SessionSnapshot {
                info,
                messages: vec![],
                more_before: false,
                total_messages: 0,
                start_seq: 0,
                layout_metas: vec![],
                last_compaction_seq: None,
                pending_permissions: vec![],
                pending_questions: vec![],
                queued: vec![],
            };
            q.enqueue_attach(
                7,
                snapshot,
                AttachPermits {
                    _connection: local.clone().try_acquire_owned().expect("local"),
                    _global: global.clone().try_acquire_owned().expect("global"),
                },
            );
        };
        let delta = || ServerFrame::Event {
            session_id: "s".into(),
            event: SessionEvent::Delta {
                message_id: "m".into(),
                index: 0,
                delta: ref_proto::Delta::Text { text: "a".into() },
            },
        };
        q.push(delta());
        q.push(delta());
        assert!(q.only_deltas());
        attach();
        q.push(delta());
        assert!(!q.only_deltas() && local.available_permits() == 0);
        assert!(matches!(
            q.drain().as_slice(),
            [
                ServerFrame::Event { .. },
                ServerFrame::Response {
                    id: 7,
                    ok: true,
                    ..
                },
                ServerFrame::Event { .. },
            ]
        ));
        assert_eq!(local.available_permits(), 1);
        for _ in 0..MAX_QUEUE {
            q.push(ServerFrame::Event {
                session_id: String::new(),
                event: SessionEvent::Closed,
            });
        }
        assert!(!q.overflow.load(Ordering::SeqCst));
        attach();
        q.push(delta());
        assert!(q.overflow.load(Ordering::SeqCst));
        assert_eq!(lock(&q.inner).frames.len(), MAX_QUEUE + 1);
        q.stop();
        q.stop();
        assert_eq!(global.available_permits(), 4);
        q.overflow.store(false, Ordering::SeqCst);
        attach();
        q.push(delta());
        assert!(q.drain().is_empty() && global.available_permits() == 4);
    }

    #[test]
    fn delta_coalescing() {
        use ref_proto::Delta;
        let q = OutQueue::default();
        let d = |t: &str| ServerFrame::Event {
            session_id: "s".into(),
            event: SessionEvent::Delta {
                message_id: "m".into(),
                index: 0,
                delta: Delta::Text { text: t.into() },
            },
        };
        q.push(d("a"));
        q.push(d("b"));
        assert!(q.only_deltas());
        q.push(ServerFrame::Toast {
            level: ref_proto::ToastLevel::Info,
            text: "x".into(),
        });
        q.push(d("c"));
        let v = q.drain();
        assert_eq!(v.len(), 3);
        match &v[0] {
            ServerFrame::Event {
                event:
                    SessionEvent::Delta {
                        delta: Delta::Text { text },
                        ..
                    },
                ..
            } => {
                assert_eq!(text, "ab")
            }
            _ => panic!(),
        }
    }

    #[tokio::test]
    async fn loaded_session_cannot_replace_winner_or_cross_delete() {
        let dir = std::env::temp_dir().join(crate::util::random_hex(16));
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dir)
        };
        #[cfg(not(unix))]
        let created = std::fs::create_dir(&dir);
        assert!(created.is_ok());
        let mut opts = HubOptions::new(dir.clone());
        opts.is_mock = true;
        opts.home = None;
        let hub = Hub::new(opts);
        // The registry must decide solely from memory.
        assert!(hub.store.close().is_ok());
        assert!(std::fs::remove_dir_all(dir).is_ok());

        let id = "ses_epoch";
        let info = SessionInfo {
            id: id.into(),
            name: id.into(),
            title: String::new(),
            agent: "build".into(),
            model: Default::default(),
            cwd: ".".into(),
            created_at: 1,
            updated_at: 1,
            status: SessionStatus::Idle,
            attached: 0,
            live: true,
            parent: None,
            must_report: false,
            context: Default::default(),
            todos: Vec::new(),
            busy_since: None,
            last_error: None,
            pinned_at: None,
            closed_at: None,
            goal: None,
        };
        let cfg = Arc::new(Config::default());
        let first = Session::new(info.clone(), Vec::new(), cfg.clone(), false, false);
        let late = Session::new(info, Vec::new(), cfg, false, false);
        let install = |candidate: &Arc<Session>, ticket: &LoadTicket| {
            let _private = candidate.lock();
            hub.install_loaded(candidate.clone(), ticket)
        };

        let initial = hub.load_epoch();
        let original = ticket(&hub, id);
        assert!(matches!(hub.loadable_session(id), Ok(None)));
        assert!(install(&first, &original).is_ok_and(|s| Arc::ptr_eq(&s, &first)));
        hub.session_installed();
        let epoch = hub.load_epoch();
        let installed = ticket(&hub, id);
        assert!(!Arc::ptr_eq(&initial, &epoch));
        assert!(install(&late, &original).is_ok_and(|s| Arc::ptr_eq(&s, &first)));
        assert!(Arc::ptr_eq(&epoch, &hub.load_epoch()));
        assert!(
            hub.remove_session(id)
                .is_some_and(|s| Arc::ptr_eq(&s, &first))
        );
        assert!(install(&late, &installed).is_err());
        assert!(install(&late, &original).is_err());

        // A history-only delete has no live removal to invalidate either ticket.
        let epoch = hub.load_epoch();
        let before = ticket(&hub, id);
        let lease = hub.begin_delete(id).unwrap();
        let during = ticket(&hub, id);
        assert!(!Arc::ptr_eq(&epoch, &hub.load_epoch()));
        assert!(hub.begin_delete(id).is_err());
        assert!(hub.loadable_session(id).is_err());
        assert!(install(&late, &during).is_err());
        drop(lease);
        assert!(install(&late, &before).is_err());
        assert!(install(&late, &during).is_err());

        let epoch = hub.load_epoch();
        let fresh = ticket(&hub, id);
        hub.insert_session(first.clone());
        assert!(!Arc::ptr_eq(&epoch, &hub.load_epoch()));
        let lease = hub.begin_delete(id).unwrap();
        assert!(hub.session(id).is_some_and(|s| Arc::ptr_eq(&s, &first)));
        assert!(hub.loadable_session(id).is_err());
        assert!(install(&late, &fresh).is_err());
        assert!(hub.remove_session(id).is_some());
        assert!(hub.loadable_session(id).is_err());
        drop(lease);
        assert!(install(&late, &ticket(&hub, id)).is_ok_and(|s| Arc::ptr_eq(&s, &late)));
        hub.session_installed();
    }

    #[test]
    fn attach_wire_json_matches_server_frame_and_trims_page_bytes() {
        use crate::session::{PAGE_BYTES, user_message};
        use ref_proto::MessageSource;

        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../proto/fixtures/session_event/info.json"))
                .unwrap();
        let info: SessionInfo = serde_json::from_value(fixture["info"].clone()).unwrap();
        let big_text = "x".repeat(PAGE_BYTES / 2 + 1024);
        let m0 = user_message(MessageSource::Human, big_text.clone(), vec![]);
        let m1 = user_message(MessageSource::Human, big_text.clone(), vec![]);
        let m2 = user_message(MessageSource::Human, big_text, vec![]);

        let make_snapshot = || SessionSnapshot {
            info: info.clone(),
            messages: vec![m0.clone(), m1.clone(), m2.clone()],
            more_before: false,
            total_messages: 3,
            start_seq: 0,
            layout_metas: vec![],
            last_compaction_seq: None,
            pending_permissions: vec![],
            pending_questions: vec![],
            queued: vec![],
        };
        let local = Arc::new(Semaphore::new(2));
        let global = Arc::new(Semaphore::new(2));
        let permits = || AttachPermits {
            _connection: local.clone().try_acquire_owned().unwrap(),
            _global: global.clone().try_acquire_owned().unwrap(),
        };

        let wire = QueuedFrame::Attach {
            id: 42,
            snapshot: Box::new(make_snapshot()),
            permits: permits(),
        }
        .into_wire_json()
        .0;
        let frame = QueuedFrame::Attach {
            id: 42,
            snapshot: Box::new(make_snapshot()),
            permits: permits(),
        }
        .into_frame()
        .0;
        assert_eq!(wire, serde_json::to_string(&frame).unwrap());

        let decoded: serde_json::Value = serde_json::from_str(&wire).unwrap();
        assert_eq!(decoded["kind"], "response");
        assert_eq!(decoded["id"], 42);
        assert_eq!(decoded["ok"], true);
        assert!(decoded["error"].is_null());
        assert!(decoded.get("code").is_none());
        let snap: SessionSnapshot =
            serde_json::from_value(decoded["result"]["snapshot"].clone()).unwrap();
        // Two messages already exceed PAGE_BYTES, so m0 is trimmed and start_seq/more_before update.
        assert_eq!(snap.messages.len(), 2);
        assert_eq!(snap.messages[0].id, m1.id);
        assert_eq!(snap.messages[1].id, m2.id);
        assert_eq!(snap.start_seq, 1);
        assert!(snap.more_before);

        // Single oversized message (> PAGE_BYTES) must still be returned intact.
        let huge = user_message(MessageSource::Human, "y".repeat(PAGE_BYTES + 4096), vec![]);
        let single_wire = QueuedFrame::Attach {
            id: 43,
            snapshot: Box::new(SessionSnapshot {
                info,
                messages: vec![huge.clone()],
                more_before: false,
                total_messages: 1,
                start_seq: 0,
                layout_metas: vec![],
                last_compaction_seq: None,
                pending_permissions: vec![],
                pending_questions: vec![],
                queued: vec![],
            }),
            permits: permits(),
        }
        .into_wire_json()
        .0;
        let single_val: serde_json::Value = serde_json::from_str(&single_wire).unwrap();
        let single_snap: SessionSnapshot =
            serde_json::from_value(single_val["result"]["snapshot"].clone()).unwrap();
        assert_eq!(single_snap.messages.len(), 1);
        assert_eq!(single_snap.messages[0].id, huge.id);
        assert_eq!(single_snap.start_seq, 0);
        assert!(!single_snap.more_before);
    }

    #[tokio::test]
    async fn directory_ignores_attached_only_changes() {
        let dir = std::env::temp_dir().join(format!("ref-hub-dir-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = HubOptions::new(dir.clone());
        opts.home = None;
        let hub = Hub::new(opts);
        let s = crate::session::Session::new(
            SessionInfo {
                id: "ses_dir".into(),
                name: "ses_dir".into(),
                title: String::new(),
                agent: "build".into(),
                model: ref_proto::ModelRef::default(),
                cwd: "/tmp".into(),
                created_at: 1,
                updated_at: 1,
                status: SessionStatus::Idle,
                attached: 0,
                live: true,
                parent: None,
                must_report: false,
                context: Default::default(),
                todos: Vec::new(),
                busy_since: None,
                last_error: None,
                pinned_at: None,
                closed_at: None,
                goal: None,
            },
            Vec::new(),
            Arc::new(Config::default()),
            false,
            false,
        );
        hub.insert_session(s.clone());

        let c1 = hub.add_conn();
        c1.lock().hello = true;
        c1.lock().initial_directory_pending = true;
        let mut directory = Directory::default();
        directory.publish(&hub);
        assert_eq!(c1.out.drain().len(), 1);

        // Changing only `attached` must NOT trigger a Sessions broadcast to existing clients,
        // while a newcomer with initial_directory_pending still gets the live count.
        s.lock().info.attached = 2;
        let newcomer = hub.add_conn();
        newcomer.lock().hello = true;
        newcomer.lock().initial_directory_pending = true;
        directory.publish(&hub);
        assert!(c1.out.drain().is_empty());
        let newcomer_frames = newcomer.out.drain();
        assert!(matches!(
            newcomer_frames.as_slice(),
            [ServerFrame::Sessions { sessions }] if sessions.len() == 1 && sessions[0].attached == 2
        ));

        // Real change (status/title) still broadcasts to everyone.
        s.lock().info.title = "Real change".into();
        directory.publish(&hub);
        assert_eq!(c1.out.drain().len(), 1);
        assert_eq!(newcomer.out.drain().len(), 1);

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(dir);
    }
}
