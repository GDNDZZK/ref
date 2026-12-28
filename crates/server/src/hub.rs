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
    ServerFrame, SessionEvent, SessionInfo, SessionStatus,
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
    LOADER.get_or_init(|| Arc::new(|cwd: &Path| Config::load(cwd))).clone()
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
            if path.is_absolute() { path } else { cwd.join(path) }
        })
        .collect()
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
type QueuedFrame = (ServerFrame, Option<PreviewPermits>);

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

/// Outgoing frame queue of one connection (coalesces consecutive deltas).
#[derive(Default)]
pub struct OutQueue {
    inner: Mutex<VecDeque<QueuedFrame>>,
    pub notify: Notify,
    pub overflow: AtomicBool,
}

impl OutQueue {
    pub fn push(&self, f: ServerFrame) {
        self.enqueue(f, None);
    }

    pub(crate) fn enqueue(&self, f: ServerFrame, permits: Option<PreviewPermits>) {
        let mut q = lock(&self.inner);
        if let ServerFrame::Event {
            session_id,
            event:
                SessionEvent::Delta {
                    message_id,
                    index,
                    delta,
                },
        } = &f
            && let Some((
                ServerFrame::Event {
                    session_id: s2,
                    event:
                        SessionEvent::Delta {
                            message_id: m2,
                            index: i2,
                            delta: d2,
                        },
                },
                _,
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
        q.push_back((f, permits));
        if q.len() > MAX_QUEUE {
            self.overflow.store(true, Ordering::SeqCst);
        }
        drop(q);
        self.notify.notify_one();
    }

    pub fn drain(&self) -> Vec<ServerFrame> {
        self.take().into_iter().map(|(frame, _)| frame).collect()
    }

    /// Keep permits attached until the writer has actually sent the large replies.
    pub(crate) fn take(&self) -> VecDeque<QueuedFrame> {
        std::mem::take(&mut *lock(&self.inner))
    }

    /// True if every queued frame is a delta (worth waiting a bit to coalesce more).
    pub(crate) fn only_deltas(&self) -> bool {
        let q = lock(&self.inner);
        !q.is_empty()
            && q.iter().all(|(f, _)| {
                matches!(
                    f,
                    ServerFrame::Event {
                        event: SessionEvent::Delta { .. },
                        ..
                    }
                )
            })
    }
}

#[derive(Default)]
pub struct ConnState {
    pub hello: bool,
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
}

impl ConnState {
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
}

impl Conn {
    pub fn lock(&self) -> MutexGuard<'_, ConnState> {
        lock(&self.st)
    }
    pub fn send(&self, f: ServerFrame) {
        self.out.push(f);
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

pub struct Hub {
    pub opts: HubOptions,
    pub store: Store,
    pub mcp: McpManager,
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    conns: Mutex<HashMap<u64, Arc<Conn>>>,
    next_conn: AtomicU64,
    next_run: AtomicU64,
    next_stamp: AtomicU64,
    pub shutdown: CancellationToken,
    pub(crate) preview_slots: Arc<Semaphore>,
    #[cfg(test)]
    pub(crate) preview_gate: std::sync::OnceLock<(Notify, Notify)>,
    dirty: Arc<Notify>,
    idle: Mutex<IdleState>,
    pub(crate) peer_msgs: Mutex<HashMap<String, PeerRecord>>,
    pub(crate) files_cache: Mutex<HashMap<String, FileList>>,
    pub(crate) binaries_cache: Mutex<BinariesCache>,
    pub(crate) config_files_lock: tokio::sync::Mutex<()>,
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
            sessions: Mutex::new(BTreeMap::new()),
            conns: Mutex::new(HashMap::new()),
            next_conn: AtomicU64::new(1),
            next_run: AtomicU64::new(1),
            next_stamp: AtomicU64::new(1),
            shutdown: CancellationToken::new(),
            preview_slots: Arc::new(Semaphore::new(GLOBAL_PREVIEWS)),
            #[cfg(test)]
            preview_gate: std::sync::OnceLock::new(),
            dirty: Arc::new(Notify::new()),
            idle: Mutex::new(IdleState::default()),
            peer_msgs: Mutex::new(HashMap::new()),
            files_cache: Mutex::new(HashMap::new()),
            binaries_cache: Mutex::new(None),
            config_files_lock: tokio::sync::Mutex::new(()),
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
        use ref_proto::{ERR_CONFIG_UNAVAILABLE, EditStatus};

        let unavailable = || ApiError::coded(ERR_CONFIG_UNAVAILABLE, "Unsafe configuration layer.");
        let home = config_files::effective_home(self);
        let guard = store::lock_read(dir)?;
        store::recover(&guard, home)?;
        let manifest = config_files::load_manifest(dir).map_err(|_| unavailable())?;
        // Match load_global_dir, not the editor selection. An explicit
        // active file replaces BOTH fallback layers.
        let mut layers = match manifest.active.as_ref() {
            Some(active) => vec![active.clone()],
            None => vec!["ref.json".to_owned(), "ref.jsonc".to_owned()],
        };
        // The injected loader has no discoverable environment. Do not add
        // host layers to mock, sandbox, or custom loader configurations.
        let production = self.opts.sandbox_cwd.is_none() && !self.opts.is_mock
            && Arc::ptr_eq(&self.opts.config_loader, &default_loader());
        let overrides = || -> Result<Vec<PathBuf>, ApiError> {
            if !production || manifest.subscriptions.is_empty() {
                return Ok(Vec::new());
            }
            let loader_home = dirs::home_dir();
            explicit_paths(loader_home.as_deref(), cwd, &|key| std::env::var(key).ok())
                .into_iter()
                .map(|path| {
                    let path = std::path::absolute(path).map_err(|_| unavailable())?;
                    store::check_path(&path)?;
                    // Resolve existing aliases and ../ through verified parents
                    // only. Retain missing leaves for snapshot's volume checks.
                    if let Ok(real) = dunce::canonicalize(&path) {
                        return Ok(real);
                    }
                    let mut prefix = path.as_path();
                    let mut tail = Vec::new();
                    loop {
                        tail.push(prefix.file_name().ok_or_else(unavailable)?);
                        prefix = prefix.parent().ok_or_else(unavailable)?;
                        if let Ok(mut real) = dunce::canonicalize(prefix) {
                            real.extend(tail.into_iter().rev());
                            return Ok(real);
                        }
                    }
                })
                .collect()
        };
        let explicit = overrides()?;
        for path in &explicit {
            layers.push(path.to_str().ok_or_else(unavailable)?.to_owned());
        }
        let checked = |raw: &str| -> Result<store::Snapshot, ApiError> {
            let target = config_files::resolve_profile(dir, home, raw).map_err(|_| unavailable())?;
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
                None | Some(EditStatus::Ready | EditStatus::Conflict | EditStatus::TrustRequired) => {}
                Some(EditStatus::BaselineMissing) => {
                    // Legacy data is usable only if migration's exact digest,
                    // schema, size and object checks all succeed.
                    store::migrate(&snap)?;
                }
                _ => return Err(unavailable()),
            }
            Ok(snap)
        };
        let before = layers.iter().map(|name| checked(name)).collect::<Result<Vec<_>, _>>()?;
        guard.finish_read()?;
        let config = self.load_config_locked(cwd);
        if overrides()? != explicit {
            return Err(unavailable());
        }
        for (name, prior) in layers.iter().zip(before) {
            if !prior.same_target(&checked(name)?) {
                return Err(unavailable());
            }
        }
        guard.finish_read()?;
        Ok(config)
    }

    /// Call only under the read barrier, or for a verified local-only view.
    pub(crate) fn load_config_locked(&self, cwd: &Path) -> Config {
        let mut config = (self.opts.config_loader)(cwd);
        if !config.warnings.is_empty()
            && self.opts.config_dir.as_deref().is_some_and(crate::subscription_store::sensitive_warnings)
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
        lock(&self.sessions).get(id).cloned()
    }

    pub fn sessions(&self) -> Vec<Arc<Session>> {
        lock(&self.sessions).values().cloned().collect()
    }

    pub(crate) fn insert_session(&self, s: Arc<Session>) {
        lock(&self.sessions).insert(s.id.clone(), s);
        self.mark_dirty();
        self.last_open.dismiss(self);
    }

    pub fn remove_session(&self, id: &str) -> Option<Arc<Session>> {
        let r = lock(&self.sessions).remove(id);
        for c in self.conns() {
            let mut st = c.lock();
            st.fg.remove(id);
            st.watch.remove(id);
        }
        self.mark_dirty();
        r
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
                st.hello && (st.watch_all || st.fg.contains(sid) || st.watch.contains(sid))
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
        self.emit(
            &st.info.id,
            SessionEvent::Info {
                info: st.info.clone(),
            },
        );
        self.mark_dirty();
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

    pub fn remove_conn(self: &Arc<Self>, id: u64) {
        let Some(c) = lock(&self.conns).remove(&id) else {
            return;
        };
        c.kill.cancel();
        let (fg, was_frontend) = {
            let mut st = c.lock();
            (st.fg.drain().collect::<Vec<String>>(), st.frontend)
        };
        for sid in fg {
            if let Some(s) = self.session(&sid) {
                let mut st = s.lock();
                st.info.attached = st.info.attached.saturating_sub(1);
                self.emit_info(&st);
            }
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

/// Debounced `Sessions` broadcast.
async fn broadcaster(hub: Weak<Hub>) {
    let mut last: Option<Vec<SessionInfo>> = None;
    loop {
        let (dirty, shutdown) = {
            let Some(h) = hub.upgrade() else { return };
            (h.dirty.clone(), h.shutdown.clone())
        };
        // The strong ref is dropped while waiting (notify_one stores a permit).
        tokio::select! {
            _ = dirty.notified() => {}
            _ = shutdown.cancelled() => return,
        }
        tokio::time::sleep(SESSIONS_DEBOUNCE).await;
        let Some(h) = hub.upgrade() else { return };
        let infos = h.infos();
        // Before the check below: attaching again in the foreground changes only `viewed`.
        h.last_open.observe(&h);
        if last.as_ref() == Some(&infos) {
            continue;
        }
        last = Some(infos.clone());
        for c in h.conns() {
            if c.lock().hello {
                c.send(ServerFrame::Sessions {
                    sessions: infos.clone(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_loader_paths_follow_load_in() {
        let home = Path::new("fixture-home");
        let cwd = Path::new("fixture-work");
        let env = |key: &str| match key {
            "OPENCODE_CONFIG" => Some("~/team.json".into()),
            "REF_CONFIG" => Some(" ref.json ".into()),
            _ => None,
        };
        assert_eq!(explicit_paths(Some(home), cwd, &env), [home.join("team.json"), cwd.join(" ref.json ")]);
        assert_eq!(explicit_paths(None, cwd, &env)[0], cwd.join("~/team.json"));
        let env = |key: &str| Some(if key == "REF_CONFIG" { "~" } else { "  " }.to_owned());
        assert_eq!(explicit_paths(Some(home), cwd, &env), [home.to_owned()]);
        let injected: ConfigLoader = Arc::new(|cwd| Config::load(cwd));
        assert!(!Arc::ptr_eq(&injected, &default_loader()));
        assert!(Arc::ptr_eq(&default_loader(), &default_loader()));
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
}
