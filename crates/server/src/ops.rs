//! Session-level operations shared by the request API and the peer tools:
//! create / load / close / persist.

use crate::api::ApiError;
use crate::hub::{CloseBatch, Conn, Hub, SidIntent, SidLease};
use crate::session::{Session, SessionState, cancel_unfinished};
#[cfg(test)]
use crate::store::final_probe::{self, Point as FP};
use crate::store::{SaveResult, SaveWait, TextBase};
use crate::update::SessionEdit;
use ref_config::Config;
use ref_proto::{HistoryChange, ModelRef, SessionEvent, SessionGoal, SessionInfo, SessionStatus};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
#[cfg(test)]
use tests::Point;

pub struct CreateOpts {
    pub cwd: String,
    pub agent: Option<String>,
    pub model: Option<ModelRef>,
    pub name: Option<String>,
    /// On name collision: append `-2`, `-3`, ... instead of failing.
    pub unique_suffix: bool,
    pub parent: Option<String>,
    pub must_report: bool,
    pub goal: Option<SessionGoal>,
}

fn unique_name(hub: &Hub, base: &str, except: Option<&str>) -> String {
    if !hub.name_taken(base, except) {
        return base.to_string();
    }
    for i in 2.. {
        let suffix = format!("-{i}");
        let max = crate::util::MAX_NAME_CHARS - suffix.chars().count();
        let stem: String = base.chars().take(max).collect();
        let cand = format!("{stem}{suffix}");
        if !hub.name_taken(&cand, except) {
            return cand;
        }
    }
    unreachable!()
}

pub(crate) fn validate_cwd(cwd: &str) -> Result<String, crate::api::ApiError> {
    let p = std::path::Path::new(cwd);
    if !p.is_absolute() {
        return Err(format!("Working directory must be absolute: {cwd}").into());
    }
    let c = dunce::canonicalize(p).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => crate::api::ApiError::coded(
            ref_proto::ERR_DIR_NOT_FOUND,
            format!("Directory does not exist: {cwd}"),
        ),
        _ => crate::api::ApiError::from(format!("Cannot access directory {cwd}: {e}")),
    })?;
    if !c.is_dir() {
        return Err(crate::api::ApiError::coded(
            ref_proto::ERR_DIR_NOT_FOUND,
            format!("Not a directory: {cwd}"),
        ));
    }
    Ok(c.to_string_lossy().to_string())
}

/// Agent used when the config has no usable default.
const FALLBACK_AGENT: &str = ref_config::DEFAULT_AGENT;

/// Directory name used for the default session name when the cwd has none (`/`).
const FALLBACK_DIR_NAME: &str = "root";

/// Characters of the directory name kept in a generated session name.
const DEFAULT_NAME_STEM_CHARS: usize = 50;

/// Random hex digits appended to a generated session name.
const NAME_SUFFIX_HEX_DIGITS: usize = 4;

/// How long closing a session or undoing waits for the running turn to stop.
pub(crate) const SESSION_STOP_WAIT: Duration = Duration::from_secs(10);

/// One deadline for freeze, abort, edits, snapshots, receipts and MCP cleanup.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);

/// Shared stop budget for all runs, not a limit on final saves.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

/// Loads the merged config for `cwd` off the async runtime.
pub(crate) async fn load_config(hub: &Arc<Hub>, cwd: &str) -> Result<Config, String> {
    load_config_in(hub, cwd, None).await
}

async fn load_config_in(
    hub: &Arc<Hub>,
    cwd: &str,
    attach: Option<&Conn>,
) -> Result<Config, String> {
    load_checked_in(hub, Path::new(cwd), attach)
        .await
        .map_err(|e| e.message)
}

pub(crate) async fn load_config_checked(hub: &Arc<Hub>, cwd: PathBuf) -> Result<Config, ApiError> {
    load_checked_in(hub, &cwd, None).await
}

async fn load_checked_in(
    hub: &Arc<Hub>,
    cwd: &Path,
    attach: Option<&Conn>,
) -> Result<Config, ApiError> {
    check_attach(hub, attach)?;
    #[cfg(test)]
    if let Some(p) = hub.w3_probe.get() {
        p.hit(Point::ConfigWait);
    }
    let guard = hub.config_files_lock.clone().lock_owned().await;
    check_attach(hub, attach)?;
    let kill = attach.map(|c| c.kill.clone());
    let hub = hub.clone();
    let cwd = cwd.to_owned();
    tokio::task::spawn_blocking(move || {
        // Dropping the waiter cannot stop recovery already running on this worker.
        let _guard = guard;
        if let Some(kill) = kill
            && (kill.is_cancelled() || hub.shutdown.is_cancelled())
        {
            #[cfg(test)]
            if let Some(p) = hub.w3_probe.get() {
                p.hit(Point::ConfigSkipped);
            }
            return Err("Connection closed.".into());
        }
        let result = hub.try_load_config(&cwd);
        #[cfg(test)]
        if let Some(p) = hub.w3_probe.get() {
            p.pause_blocking(Point::ConfigWork);
        }
        result
    })
    .await
    .map_err(|_| {
        ApiError::coded(
            ref_proto::ERR_CONFIG_UNAVAILABLE,
            "Config loading was interrupted.",
        )
    })?
}

/// The requested agent if usable, else the config default, else the first visible agent.
fn resolve_agent(cfg: &Config, requested: Option<String>) -> Result<String, String> {
    match requested.filter(|a| !a.trim().is_empty()) {
        Some(a) if a == ref_config::COMPACTION_AGENT => {
            Err(format!("Agent {a} is internal and cannot run a session."))
        }
        Some(a) if cfg.agents.contains_key(&a) => Ok(a),
        Some(a) => Err(format!("Unknown agent: {a}")),
        None if cfg.default_agent != ref_config::COMPACTION_AGENT
            && cfg.agents.contains_key(&cfg.default_agent) =>
        {
            Ok(cfg.default_agent.clone())
        }
        None => Ok(cfg
            .agents
            .values()
            .find(|a| !a.hidden && a.name != ref_config::COMPACTION_AGENT)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| FALLBACK_AGENT.into())),
    }
}

/// The requested model if configured, else the agent's default.
fn resolve_model(
    cfg: &Config,
    agent: &str,
    requested: Option<ModelRef>,
) -> Result<ModelRef, String> {
    let Some(m) = requested else {
        return Ok(cfg.default_model_for(agent).unwrap_or_default());
    };
    if cfg.model(&m).is_none() {
        return Err(format!("Model {} is not configured.", m.key()));
    }
    Ok(m)
}

/// The given name (made unique when allowed), or `<dir>-<hex>` derived from the cwd.
fn pick_name(
    hub: &Hub,
    cwd: &str,
    name: Option<String>,
    unique_suffix: bool,
) -> Result<String, String> {
    let Some(n) = name else {
        let base = std::path::Path::new(cwd)
            .file_name()
            .and_then(|x| x.to_str())
            .filter(|x| !x.is_empty())
            .unwrap_or(FALLBACK_DIR_NAME);
        let base: String = base.chars().take(DEFAULT_NAME_STEM_CHARS).collect();
        loop {
            let cand = format!("{base}-{}", crate::util::random_hex(NAME_SUFFIX_HEX_DIGITS));
            if !hub.name_taken(&cand, None) {
                return Ok(cand);
            }
        }
    };
    let n = crate::util::normalize_name(&n)?;
    if !hub.name_taken(&n, None) {
        return Ok(n);
    }
    if unique_suffix {
        return Ok(unique_name(hub, &n, None));
    }
    Err(format!("A live session named \"{n}\" already exists."))
}

pub async fn create_session(
    hub: &Arc<Hub>,
    o: CreateOpts,
) -> Result<Arc<Session>, crate::api::ApiError> {
    let cwd = validate_cwd(&hub.effective_cwd(&o.cwd))?;
    let cfg = load_config_checked(hub, std::path::PathBuf::from(&cwd)).await?;
    for w in &cfg.warnings {
        tracing::warn!("config: {w}");
    }
    let model_explicit = o.model.is_some();
    let agent = resolve_agent(&cfg, o.agent)?;
    let model = resolve_model(&cfg, &agent, o.model)?;
    let name = pick_name(hub, &cwd, o.name, o.unique_suffix)?;
    let now = ref_proto::now_ms();
    let context = crate::models::context_for(&cfg, &model);
    let goal = match o.goal {
        Some(g) => {
            crate::goal::normalize_goal(std::path::Path::new(&cwd), hub.opts.home.as_deref(), g)?
        }
        None => None,
    };
    let has_goal = goal.is_some();
    let info = SessionInfo {
        id: crate::util::new_session_id(),
        name,
        title: String::new(),
        agent,
        model,
        cwd,
        created_at: now,
        updated_at: now,
        status: SessionStatus::Idle,
        attached: 0,
        live: true,
        parent: o.parent,
        must_report: o.must_report,
        context,
        todos: Vec::new(),
        busy_since: None,
        last_error: None,
        pinned_at: None,
        closed_at: None,
        goal,
    };
    let cfg = Arc::new(cfg);
    let s = Session::new(info, Vec::new(), cfg.clone(), false, false);
    {
        let mut st = s.lock();
        st.model_explicit = model_explicit;
        st.force_persist = has_goal;
    }
    hub.insert_fresh(s.clone())?;
    hub.mcp.start_servers(&cfg);
    watch_text_conflict(hub, &s);
    if has_goal {
        persist(hub, &s);
    }
    tracing::info!(session = %s.id, "session created");
    Ok(s)
}

pub(crate) const SAVE_CONFLICT: &str =
    "保存冲突，本次更改仅在内存。请先复制未保存内容，勿关闭或更新。";
const SESSION_GONE: &str = "Session is no longer available.";

pub(crate) fn registered(hub: &Hub, s: &Session) -> bool {
    hub.session(&s.id).is_some_and(|now| std::ptr::eq(&*now, s))
}

/// A route snapshot, not a reservation or authority to load a replacement session.
pub(crate) struct ReloadTicket {
    session: Arc<Session>,
    epoch: Arc<()>,
    pub(crate) cfg: Arc<Config>,
    pub(crate) cwd: String,
    agent: String,
    model: ModelRef,
    explicit: bool,
}

pub(crate) fn ticket(s: &Arc<Session>, st: &SessionState) -> ReloadTicket {
    ReloadTicket {
        session: s.clone(),
        epoch: st.route_epoch.clone(),
        cfg: st.cfg.clone(),
        cwd: st.info.cwd.clone(),
        agent: st.info.agent.clone(),
        model: st.info.model.clone(),
        explicit: st.model_explicit,
    }
}

fn matches_reload(s: &Arc<Session>, st: &SessionState, t: &ReloadTicket) -> bool {
    Arc::ptr_eq(s, &t.session)
        && Arc::ptr_eq(&st.route_epoch, &t.epoch)
        && Arc::ptr_eq(&st.cfg, &t.cfg)
        && st.info.cwd == t.cwd
        && st.info.agent == t.agent
        && st.info.model == t.model
        && st.model_explicit == t.explicit
}

pub(crate) fn check_reload(
    hub: &Hub,
    s: &Arc<Session>,
    st: &SessionState,
    t: &ReloadTicket,
) -> Result<(), ApiError> {
    crate::api::editable(hub, s, st)?;
    if !matches_reload(s, st, t) {
        return Err(ApiError::coded(
            ref_proto::ERR_CONFIG_STALE,
            "Session changed. Please retry.",
        ));
    }
    Ok(())
}

/// Check only under the source session lock.
pub(crate) fn update_held(hub: &Hub, s: &Session, st: &SessionState) -> bool {
    st.handoff_queue.is_some() || hub.update.deferred_update_tool_for(&s.id).is_some()
}

pub(crate) fn combined_conflict() -> String {
    format!("{SAVE_CONFLICT}\n{}", crate::api::HISTORY_BARRIER)
}

// Called under the original session lock. An observer with this session open
// must not lose the barrier if this notice follows its Attach warning. WatchAll
// alone is a subscription but not an Attach to this session.
fn emit_barrier_conflict(hub: &Hub, sid: &str) {
    for conn in hub.conns() {
        let combined = {
            let c = conn.lock();
            if conn.kill.is_cancelled() || !c.subscribed_to(sid) {
                continue;
            }
            c.readonly && (c.fg.contains(sid) || c.watch.contains(sid))
        };
        let text = if combined {
            combined_conflict()
        } else {
            SAVE_CONFLICT.into()
        };
        conn.send(ref_proto::ServerFrame::Event {
            session_id: sid.into(),
            event: SessionEvent::Error { text },
        });
    }
}

fn watch_text_conflict(hub: &Arc<Hub>, s: &Arc<Session>) {
    #[cfg(test)]
    if let Some(p) = hub.w3_probe.get() {
        p.hit(Point::WatchEnter);
    }
    let base = s.lock().text_base.clone();
    let notice = base.wait_conflict();
    let shutdown = hub.shutdown.clone();
    #[cfg(test)]
    let exit = final_probe::Watch(hub.store.path.clone(), s.id.clone());
    let (hub, session, base) = (
        Arc::downgrade(hub),
        Arc::downgrade(s),
        Arc::downgrade(&base),
    );
    tokio::spawn(async move {
        #[cfg(test)]
        let _exit = exit;
        tokio::select! {
            _ = shutdown.cancelled() => return,
            failed = notice => if !failed { return; },
        }
        #[cfg(test)]
        let probe = hub.upgrade().and_then(|h| h.w3_probe.get().cloned());
        #[cfg(test)]
        if let Some(p) = &probe {
            p.pause(Point::WatchReady).await;
        }
        if let (Some(hub), Some(s), Some(base)) = (hub.upgrade(), session.upgrade(), base.upgrade())
        {
            let st = s.lock();
            if registered(&hub, &s)
                && Arc::ptr_eq(&base, &st.text_base)
                && !hub.shutdown.is_cancelled()
            {
                if st.history_barrier {
                    emit_barrier_conflict(&hub, &s.id);
                } else {
                    hub.emit(
                        &s.id,
                        SessionEvent::Error {
                            text: SAVE_CONFLICT.into(),
                        },
                    );
                }
            }
        }
        #[cfg(test)]
        if let Some(p) = probe {
            p.hit(Point::WatchDone);
        }
    });
}

fn loaded(hub: &Hub, s: Arc<Session>, owner: Option<&SidLease>) -> Result<Arc<Session>, String> {
    let st = s.lock();
    if st.closed
        || !hub
            .loadable_for(&s.id, owner)?
            .is_some_and(|now| Arc::ptr_eq(&now, &s))
    {
        return Err(SESSION_GONE.into());
    }
    drop(st);
    Ok(s)
}

/// Live session by id, loading it from disk if necessary.
pub async fn get_or_load(hub: &Arc<Hub>, id: &str) -> Result<Arc<Session>, String> {
    get_or_load_in(hub, id, None, None, false).await
}

// The first save must include the claimed tool result, not loader cancellation.
pub(crate) async fn load_update_caller(hub: &Arc<Hub>, id: &str) -> Result<Arc<Session>, String> {
    get_or_load_in(hub, id, None, None, true).await
}

pub(crate) async fn load_for_attach(
    hub: &Arc<Hub>,
    id: &str,
    conn: &Conn,
) -> Result<Arc<Session>, String> {
    // Only the request owns its ticket, edit and admission permits. Detached
    // blocking reads cannot install or subscribe on behalf of a cancelled waiter.
    tokio::select! {
        biased;
        _ = conn.kill.cancelled() => Err("Connection closed.".into()),
        _ = hub.shutdown.cancelled() => Err("Connection closed.".into()),
        result = get_or_load_in(hub, id, None, Some(conn), false) => result,
    }
}

fn check_attach(hub: &Hub, attach: Option<&Conn>) -> Result<(), String> {
    if let Some(c) = attach
        && (c.kill.is_cancelled() || hub.shutdown.is_cancelled() || c.lock().readonly)
    {
        return Err("Connection closed.".into());
    }
    Ok(())
}

async fn get_or_load_in(
    hub: &Arc<Hub>,
    id: &str,
    owner: Option<&SidLease>,
    attach: Option<&Conn>,
    defer_save: bool,
) -> Result<Arc<Session>, String> {
    check_attach(hub, attach)?;
    let ticket = hub.load_ticket(id)?;
    if let Some(s) = hub.loadable_for(id, owner)? {
        return loaded(hub, s, owner);
    }
    check_attach(hub, attach)?;
    let store = hub.store.clone();
    let id2 = id.to_string();
    #[cfg(test)]
    let probe = hub.w3_probe.get().cloned();
    let history = tokio::task::spawn_blocking(move || {
        let result = store.load_for_live(&id2);
        #[cfg(test)]
        if let Some(p) = probe {
            p.pause_blocking(Point::DbResult);
        }
        result
    })
    .await;
    check_attach(hub, attach)?;
    let crate::store::LiveLoad {
        mut p,
        base,
        dup_anchor,
    } = history
        .map_err(|_| SESSION_GONE)?
        .map_err(|_| crate::hub::LOAD_UNAVAILABLE)?;
    #[cfg(test)]
    crate::hub::tests::pause_at("read-history");
    if let Some(s) = hub.loadable_for(id, owner)? {
        return loaded(hub, s, owner);
    }
    let cfg = load_config_in(hub, &p.info.cwd, attach).await;
    check_attach(hub, attach)?;
    let cfg = cfg?;
    if let Some(s) = hub.loadable_for(id, owner)? {
        return loaded(hub, s, owner);
    }
    let had_closed_at = p.info.closed_at.is_some();
    p.info.live = true;
    p.info.status = SessionStatus::Idle;
    p.info.attached = 0;
    p.info.closed_at = None;
    p.info.name = unique_name(hub, &p.info.name, Some(&p.info.id));
    let s = Session::new(
        p.info,
        p.messages,
        Arc::new(Config::default()),
        p.reported,
        p.context_notice,
    );
    let (info_changed, explicit_changed, cfg) = {
        let mut st = s.lock();
        st.model_explicit = p.model_explicit;
        st.window_start_seq = p.window_start_seq;
        st.text_base = base;
        st.dup_anchor = dup_anchor;
        st.history_barrier = st.dup_anchor.is_some()
            || (st.window_start_seq > 0
                && !st.messages.first().is_some_and(|m| {
                    m.role == ref_proto::Role::User
                        && m.source == ref_proto::MessageSource::Compaction
                }));
        if st.window_start_seq < st.text_base.id_floor()
            || (st.history_barrier && (st.window_start_seq == 0 || st.dup_anchor.is_none()))
            || st
                .messages
                .iter()
                .any(|m| !crate::store::valid_id(&m.id) || st.text_base.ambiguous(&m.id))
        {
            return Err(SESSION_GONE.into());
        }
        let first = st.writable_from().ok_or(SESSION_GONE)?;
        cancel_unfinished(
            &mut st.messages[first..],
            crate::engine::CANCELLED_OUTPUT,
            None,
        );
        // Restore must instead commit its private candidate before installation.
        if owner.is_some() {
            return Err(SESSION_GONE.into());
        }
        check_attach(hub, attach)?;
        #[cfg(test)]
        crate::hub::tests::pause_at("install");
        #[cfg(test)]
        if let Some(p) = hub.w3_probe.get() {
            p.pause_blocking(Point::Candidate);
        }
        let winner = match attach {
            Some(c) => hub.install_checked(s.clone(), &ticket, None, Some(&c.kill))?,
            None => hub.install_loaded(s.clone(), &ticket)?,
        };
        if !Arc::ptr_eq(&winner, &s) {
            #[cfg(test)]
            if let Some(p) = hub.w3_probe.get() {
                p.hit(Point::OtherWinner);
            }
            drop(st);
            return loaded(hub, winner, owner);
        }
        #[cfg(test)]
        {
            if let Some(p) = hub.w3_probe.get() {
                p.hit(Point::Installed);
            }
            crate::hub::tests::pause_at("installed");
        }
        let (info, explicit) = apply_reloaded_config(hub, &mut st, cfg);
        #[cfg(test)]
        if let Some(p) = hub.w3_probe.get() {
            p.hit(Point::Applied);
        }
        (info, explicit, st.cfg.clone())
    };
    hub.session_installed();
    watch_text_conflict(hub, &s);
    #[cfg(test)]
    if let Some(p) = hub.w3_probe.get() {
        p.hit(Point::Watched);
    }
    hub.mcp.start_servers(&cfg);
    #[cfg(test)]
    if let Some(p) = hub.w3_probe.get() {
        p.hit(Point::Started);
    }
    if !defer_save && (info_changed || explicit_changed || had_closed_at) {
        persist(hub, &s);
        #[cfg(test)]
        if let Some(p) = hub.w3_probe.get() {
            p.hit(Point::Saving);
        }
    }
    loaded(hub, s, owner)
}

/// Queue an (incremental) save of the session; sessions that never had a message are skipped.
pub fn persist(hub: &Hub, s: &Session) {
    #[cfg(test)]
    if let Some(p) = hub.w3_probe.get() {
        p.hit(Point::PersistEnter);
    }
    persist_locked(hub, s, &s.lock(), false);
}

/// Serialize snapshot through enqueue. Success is not a database receipt.
pub(crate) fn persist_locked(hub: &Hub, s: &Session, st: &SessionState, force: bool) -> bool {
    if st.closed || !registered(hub, s) || st.text_base.conflicted() {
        return false;
    }
    let Some(mut snapshot) = st.persisted_locked() else {
        st.text_base.mark_conflict();
        tracing::warn!("conflicting session handoff; save refused");
        return false;
    };
    snapshot.force_persist |= force;
    #[cfg(test)]
    tests::after_snapshot();
    #[cfg(test)]
    tests::SAVES.set(tests::SAVES.get() + 1);
    hub.store.save_live(snapshot, st.text_base.clone())
}

pub(crate) fn enqueue_checked_locked(
    hub: &Hub,
    s: &Session,
    st: &SessionState,
    force: bool,
    deadline: Option<tokio::time::Instant>,
) -> Result<SaveWait, String> {
    let in_time = || {
        if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
            Err("Final save not queued before shutdown deadline.".to_string())
        } else {
            Ok(())
        }
    };
    in_time()?;
    if st.closed || !registered(hub, s) || st.text_base.conflicted() {
        return Err(SAVE_CONFLICT.into());
    }
    in_time()?;
    let Some(mut snapshot) = st.persisted_locked() else {
        st.text_base.mark_conflict();
        return Err(SAVE_CONFLICT.into());
    };
    snapshot.force_persist |= force;
    in_time()?;
    hub.store
        .save_checked(snapshot, st.text_base.clone())
        .map_err(|_| SAVE_CONFLICT.into())
}

/// Abort, persist and unload a live session; clients learn of the new history entry.
pub async fn close_session(hub: &Arc<Hub>, s: &Arc<Session>) {
    let Ok(edit) = hub.update.session_edit() else {
        tracing::warn!("session close blocked by update");
        return;
    };
    if close_in_edit(hub, s, &edit).await.is_err() {
        tracing::warn!("session close failed");
    }
}

struct CloseDraft {
    hub: std::sync::Weak<Hub>,
    attached: u32,
    session: Arc<Session>,
    base: Arc<TextBase>,
    previous: Option<i64>,
    armed: bool,
}

impl Drop for CloseDraft {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut st = self.session.lock();
        if st.closed && Arc::ptr_eq(&self.base, &st.text_base) {
            st.closed = false;
            st.invalidate_route();
            st.info.closed_at = self.previous;
            #[cfg(test)]
            self.base.w3_restored();
            self.base.mark_conflict();
            if st.info.attached != self.attached
                && let Some(hub) = self.hub.upgrade()
                && registered(&hub, &self.session)
            {
                hub.emit_info(&st);
            }
        }
    }
}

fn can_close(
    hub: &Hub,
    s: &Session,
    st: &SessionState,
    owner: &SidLease,
    peer: bool,
) -> Result<(), String> {
    if owner.sid != s.id
        || !matches!(owner.kind, SidIntent::Close | SidIntent::Delete)
        || !hub.owns_sid(owner)
        || st.closed
        || !registered(hub, s)
        || hub.shutdown.is_cancelled()
    {
        return Err(SESSION_GONE.into());
    }
    if st.text_base.conflicted() {
        return Err(SAVE_CONFLICT.into());
    }
    if update_held(hub, s, st) {
        return Err("Session update is in progress. Please retry.".into());
    }
    if peer && st.info.attached > 0 {
        return Err(format!(
            "Cannot close \"{}\": it is a foreground session (a user is attached).",
            st.info.name
        ));
    }
    Ok(())
}

pub(crate) async fn close_in_edit(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    edit: &SessionEdit,
) -> Result<(), String> {
    close_in_batch(hub, s, edit, None).await
}

pub(crate) async fn close_in_batch<'a>(
    hub: &'a Arc<Hub>,
    s: &Arc<Session>,
    edit: &SessionEdit,
    batch: Option<&mut CloseBatch<'a>>,
) -> Result<(), String> {
    let owner = Arc::new(hub.begin_sid(&s.id, SidIntent::Close)?);
    close_inner(hub, s, edit, &owner, false, batch).await
}

pub(crate) async fn close_peer_in_edit(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    edit: &SessionEdit,
) -> Result<(), String> {
    let owner = Arc::new(hub.begin_sid(&s.id, SidIntent::Close)?);
    #[cfg(test)]
    crate::hub::tests::pause_at("peer-close-reserved");
    close_inner(hub, s, edit, &owner, true, None).await
}

pub(crate) async fn close_owned(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    edit: &SessionEdit,
    owner: &Arc<SidLease>,
) -> Result<(), String> {
    if owner.kind != SidIntent::Delete {
        return Err(SESSION_GONE.into());
    }
    close_inner(hub, s, edit, owner, false, None).await
}

async fn close_inner<'a>(
    hub: &'a Arc<Hub>,
    s: &Arc<Session>,
    _edit: &SessionEdit,
    owner: &Arc<SidLease>,
    peer: bool,
    batch: Option<&mut CloseBatch<'a>>,
) -> Result<(), String> {
    {
        let mut st = s.lock();
        can_close(hub, s, &st, owner, peer)?;
        crate::engine::abort_locked(hub, s, &mut st, true);
    }
    if !crate::engine::wait_idle(s, SESSION_STOP_WAIT).await {
        return Err("The session did not stop in time.".into());
    }
    // Ordinary closes don't block the directory while waiting for the engine.
    let mut single;
    let batch = match batch {
        Some(batch) => batch,
        None => {
            single = hub.close_batch().await;
            &mut single
        }
    };
    let deadline = tokio::time::Instant::now() + SESSION_STOP_WAIT;
    let (closed_info, mut draft, queued) = {
        let mut st = s.lock();
        can_close(hub, s, &st, owner, peer)?;
        if st.run.is_some() {
            return Err("Session restarted. Please retry close.".into());
        }
        let Some(mut snapshot) = st.persisted_locked() else {
            st.text_base.mark_conflict();
            return Err(SAVE_CONFLICT.into());
        };
        let previous = st.info.closed_at;
        st.closed = true;
        st.invalidate_route();
        st.info.closed_at = Some(ref_proto::now_ms());
        snapshot.info.closed_at = st.info.closed_at;
        let info = snapshot.info.clone();
        let base = st.text_base.clone();
        let queued = hub.store.save_checked(snapshot, base.clone());
        let draft = CloseDraft {
            hub: Arc::downgrade(hub),
            attached: st.info.attached,
            session: s.clone(),
            base,
            previous,
            armed: true,
        };
        (info, draft, queued)
    };
    // Propagate only outside the session lock: dropping the guard takes it again.
    let wait = queued.map_err(|_| SAVE_CONFLICT)?;
    let receipt = tokio::task::spawn_blocking(move || {
        wait.wait(deadline.saturating_duration_since(tokio::time::Instant::now()))
    });
    if !matches!(
        tokio::time::timeout_at(deadline, receipt).await,
        Ok(Ok(Ok(_)))
    ) {
        return Err(SAVE_CONFLICT.into());
    }
    {
        let mut st = s.lock();
        if !st.closed
            || st.run.is_some()
            || !registered(hub, s)
            || !Arc::ptr_eq(&draft.base, &st.text_base)
        {
            return Err(SESSION_GONE.into());
        }
        if draft.base.conflicted() || tokio::time::Instant::now() >= deadline {
            return Err(SAVE_CONFLICT.into());
        }
        finish_close_owned(
            hub,
            s,
            &mut st,
            owner,
            closed_info.closed_at.ok_or(SESSION_GONE)?,
            batch,
        )?;
        draft.armed = false;
    }
    announce_closed(hub, closed_info).await;
    tracing::info!(session = %s.id, "session closed");
    Ok(())
}

/// Only after the final save (or sealed stash transfer) has been confirmed.
pub(crate) fn finish_close_owned(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    st: &mut SessionState,
    owner: &Arc<SidLease>,
    at: i64,
    batch: &mut CloseBatch<'_>,
) -> Result<(), String> {
    let prepared = match owner.kind {
        SidIntent::Close | SidIntent::Delete => st.closed && st.info.closed_at == Some(at),
        #[cfg(test)]
        SidIntent::Stash => !st.closed,
        _ => false,
    };
    if !prepared
        || st.run.is_some()
        || owner.sid != s.id
        || !hub.owns_sid(owner)
        || !registered(hub, s)
    {
        return Err(SESSION_GONE.into());
    }
    st.closed = true;
    st.invalidate_route();
    st.info.closed_at = Some(at);
    hub.retire_locked(s, owner, batch)
}

/// The caller retains the same sid reservation through the last enqueue.
pub(crate) async fn announce_closed(hub: &Arc<Hub>, closed_info: SessionInfo) {
    let live_ids: Vec<String> = hub.infos().into_iter().map(|i| i.id).collect();
    let store = hub.store.clone();
    let sid = closed_info.id.clone();
    if let Ok((saved, total)) = tokio::task::spawn_blocking(move || {
        let saved = store.exists(&sid);
        let total = store.total_history_sessions(&live_ids);
        (saved, total)
    })
    .await
        && saved
    {
        #[cfg(test)]
        crate::hub::tests::pause_at("announce");
        hub.broadcast_history_changed(
            Some(HistoryChange::Upserted {
                session: closed_info,
            }),
            total,
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FinalPhase {
    Freeze,
    Edits,
    Snapshots,
    Receipts,
    Cleanup,
    Done,
}

enum FinalState {
    Confirmed(SaveResult),
    Unconfirmed,
}

struct FinalSlot {
    base: Arc<TextBase>,
    force: bool,
    state: std::sync::OnceLock<FinalState>,
    #[cfg(test)]
    probe: (PathBuf, String),
}

impl FinalSlot {
    fn finish(&self, result: Option<SaveResult>) {
        let confirmed = result
            .filter(|r| !self.base.conflicted() && (!self.force || *r == SaveResult::Committed));
        let state = confirmed.map_or(FinalState::Unconfirmed, FinalState::Confirmed);
        if self.state.set(state).is_err() {
            return;
        }
        if confirmed.is_none() {
            self.base.mark_conflict();
            tracing::warn!("session save not confirmed on shutdown");
        }
        #[cfg(test)]
        if let Some(done) = confirmed {
            let point = if done == SaveResult::Committed {
                FP::Received
            } else {
                FP::Skipped
            };
            final_probe::hit(&self.probe.0, &self.probe.1, point);
        }
    }
}

// Owned by the async caller, not the potentially queued blocking job.
struct FinalGuard {
    phase: FinalPhase,
    slots: Vec<Arc<FinalSlot>>,
}

impl FinalGuard {
    fn settle(&self) {
        let (mut committed, mut skipped, mut unconfirmed) = (0usize, 0usize, 0usize);
        for slot in &self.slots {
            if slot.state.get().is_none() {
                slot.finish(None);
            }
            match slot.state.get() {
                Some(FinalState::Confirmed(SaveResult::Committed)) => committed += 1,
                Some(FinalState::Confirmed(SaveResult::SkippedEmpty)) => skipped += 1,
                _ => {
                    // A worker may have won set(Unconfirmed) just before cancellation.
                    slot.base.mark_conflict();
                    unconfirmed += 1;
                }
            }
        }
        tracing::debug!(committed, skipped, unconfirmed, "shutdown receipts");
    }
}

impl Drop for FinalGuard {
    fn drop(&mut self) {
        if !matches!(self.phase, FinalPhase::Cleanup | FinalPhase::Done) {
            self.settle();
        }
    }
}

// Nothing in this worker can enqueue another write or extend the deadline.
// The return value is the FIFO barrier alone, never a session receipt.
fn wait_final(
    pending: Vec<(Arc<FinalSlot>, SaveWait)>,
    flush: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    deadline: std::time::Instant,
) -> bool {
    use std::time::Instant;
    #[cfg(test)]
    let probe = pending.first().map(|(slot, _)| slot.probe.0.clone());
    for (slot, wait) in pending {
        if slot.state.get().is_some() {
            return false;
        }
        #[cfg(test)]
        final_probe::hit(&slot.probe.0, &slot.probe.1, FP::AwaitSave);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let result = wait.wait(remaining).ok();
        if Instant::now() >= deadline {
            return false;
        }
        slot.finish(result);
    }
    let Some(rx) = flush else {
        return false;
    };
    #[cfg(test)]
    if let Some(path) = probe {
        final_probe::hit(&path, "", FP::AwaitBarrier);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    !remaining.is_zero()
        && matches!(rx.recv_timeout(remaining), Ok(Ok(())))
        && Instant::now() < deadline
}

/// Graceful shutdown is best effort, not evidence that any particular draft is durable.
pub async fn shutdown_all(hub: &Arc<Hub>) {
    let deadline = tokio::time::Instant::now() + SHUTDOWN_TIMEOUT;
    #[cfg(test)]
    final_probe::hit(&hub.store.path, "", FP::Start);
    let mut guard = FinalGuard {
        phase: FinalPhase::Freeze,
        slots: Vec::new(),
    };
    let work = shutdown_all_until(hub, deadline, &mut guard);
    if tokio::time::timeout_at(deadline, work).await.is_err()
        || tokio::time::Instant::now() >= deadline
    {
        match guard.phase {
            FinalPhase::Freeze | FinalPhase::Edits | FinalPhase::Snapshots => {
                tracing::warn!(phase = ?guard.phase, "shutdown timed out; final saves may not have been queued")
            }
            FinalPhase::Receipts => {
                tracing::warn!("shutdown timed out; final saves or store barrier not confirmed")
            }
            FinalPhase::Cleanup | FinalPhase::Done => {
                tracing::warn!("shutdown timed out during cleanup")
            }
        }
    }
}

async fn shutdown_all_until(
    hub: &Arc<Hub>,
    deadline: tokio::time::Instant,
    guard: &mut FinalGuard,
) {
    use tokio::time::{Instant, timeout_at};
    let expired = || Instant::now() >= deadline;
    if expired() {
        return;
    }
    hub.last_open.freeze(hub);
    if expired() {
        return;
    }
    for s in hub.sessions() {
        if expired() {
            return;
        }
        crate::engine::abort(hub, &s, true);
    }
    if expired() {
        return;
    }
    guard.phase = FinalPhase::Edits;
    let edits = hub.update.settle_edits().await;
    if expired() {
        return;
    }
    #[cfg(test)]
    final_probe::hit(&hub.store.path, "", FP::Settled);

    guard.phase = FinalPhase::Snapshots;
    let sessions = hub.sessions();
    for s in &sessions {
        if expired() {
            return;
        }
        let mut st = s.lock();
        if expired() {
            return;
        }
        if st.run.is_some() {
            crate::engine::abort_locked(hub, s, &mut st, true);
        }
    }
    // If edits took most of the budget, give the remainder to saving.
    if expired() {
        return;
    }
    let now = Instant::now();
    let stop = (now + SHUTDOWN_WAIT).min(deadline.checked_sub(SHUTDOWN_WAIT).unwrap_or(now));
    let mut pending = Vec::with_capacity(sessions.len());
    for s in sessions {
        if expired() {
            return;
        }
        let running = s.lock().run.is_some();
        let now = Instant::now();
        if running && now < stop {
            #[cfg(test)]
            final_probe::hit(&hub.store.path, &s.id, FP::WaitingRun);
            if Instant::now() < stop {
                let _ = timeout_at(stop, crate::engine::wait_idle(&s, stop - now)).await;
            }
        }
        if expired() {
            return;
        }
        let (still_running, queued) = {
            let st = s.lock();
            if expired() {
                return;
            }
            let result = enqueue_checked_locked(hub, &s, &st, false, Some(deadline));
            if let Ok(wait) = result {
                let slot = Arc::new(FinalSlot {
                    base: st.text_base.clone(),
                    force: st.force_persist,
                    state: std::sync::OnceLock::new(),
                    #[cfg(test)]
                    probe: (hub.store.path.clone(), s.id.clone()),
                });
                guard.slots.push(slot.clone());
                pending.push((slot, wait));
                (st.run.is_some(), true)
            } else {
                (st.run.is_some(), false)
            }
        };
        if still_running {
            tracing::warn!("session still running; shutdown snapshot is not terminal");
        }
        if !queued {
            tracing::warn!("session not queued for final save");
        }
    }
    drop(edits);
    if expired() {
        return;
    }
    guard.phase = FinalPhase::Receipts;
    let flush = hub.store.queue_flush().ok();
    if expired() {
        return;
    }
    #[cfg(test)]
    let path = hub.store.path.clone();
    let worker = tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        let _end = final_probe::WorkerEnd(path);
        wait_final(pending, flush, deadline.into_std())
    });
    if expired() {
        return;
    }
    let barrier = matches!(worker.await, Ok(true)) && !expired();
    guard.settle();
    if !barrier {
        tracing::warn!("session store barrier not confirmed on shutdown");
    } else {
        #[cfg(test)]
        final_probe::hit(&hub.store.path, "", FP::Flushed);
    }
    if expired() {
        return;
    }
    guard.phase = FinalPhase::Cleanup;
    hub.last_open.release();
    if expired() {
        return;
    }
    hub.mcp.close_all().await;
    if !expired() {
        guard.phase = FinalPhase::Done;
    }
}

fn push_unique_warnings(dst: &mut Vec<String>, src: &[String]) {
    for w in src {
        if !dst.contains(w) {
            tracing::warn!("config: {w}");
            dst.push(w.clone());
        }
    }
}

/// Applies a freshly loaded `new_cfg` to `st` (session lock held).
/// Returns `(info_changed, explicit_changed)`.
pub(crate) fn apply_reloaded_config(
    hub: &Arc<Hub>,
    st: &mut crate::session::SessionState,
    new_cfg: Config,
) -> (bool, bool) {
    #[cfg(test)]
    if let Some(p) = hub.w3_probe.get() {
        p.hit(Point::ApplyEnter);
    }
    let old_info = st.info.clone();
    let old_explicit = st.model_explicit;
    let mut switched_from = None;

    if st.info.agent == ref_config::COMPACTION_AGENT || !new_cfg.agents.contains_key(&st.info.agent)
    {
        let fallback = resolve_agent(&new_cfg, None).unwrap_or_else(|_| FALLBACK_AGENT.into());
        if st.info.agent != fallback {
            switched_from = Some(std::mem::replace(&mut st.info.agent, fallback));
        }
    }

    let use_default_model = !st.model_explicit
        || st.info.model.provider.is_empty()
        || new_cfg.model(&st.info.model).is_none();
    if use_default_model {
        let mut next_model = new_cfg
            .default_model_for(&st.info.agent)
            .unwrap_or_default();
        let same_base_model = !st.model_explicit
            && next_model.provider == st.info.model.provider
            && next_model.model == st.info.model.model;
        if same_base_model
            && next_model.variant.is_none()
            && let Some(ref cur_variant) = st.info.model.variant
            && crate::models::variants(&new_cfg, &next_model).contains(cur_variant)
        {
            next_model.variant = Some(cur_variant.clone());
        }
        st.info.model = next_model;
        st.model_explicit = false;
    } else if let Some(ref v) = st.info.model.variant {
        let valid = crate::models::variants(&new_cfg, &st.info.model);
        if !valid.contains(v) {
            st.info.model.variant = None;
        }
    }

    st.info.context =
        crate::models::context_keeping_used(&new_cfg, &st.info.model, st.info.context.used);
    st.cfg = Arc::new(new_cfg);
    st.invalidate_route();
    st.system = None;

    if let Some(old_agent) = switched_from {
        crate::agent_switch::switched(hub, st, &old_agent);
    }

    let info_changed = st.info != old_info;
    let explicit_changed = st.model_explicit != old_explicit;
    if info_changed {
        hub.emit_info(st);
    }
    (info_changed, explicit_changed)
}

/// Reloads configuration across all live sessions and reconciles MCP servers.
/// Broadcasts `ServerFrame::ConfigChanged` to connected frontends and returns deduplicated warnings.
pub async fn reload_all(hub: &Arc<Hub>, trigger_cwd: Option<&str>) -> Result<Vec<String>, String> {
    let trigger = trigger_cwd.map(|c| reload_cwd(hub, c.trim())).transpose()?;
    let (pending, configs, warnings) = prepare_reload(hub, trigger.as_deref(), Vec::new()).await?;
    apply_pending(hub, &pending, &configs)?;
    finish_reload(hub, &configs, None, &warnings);
    Ok(warnings)
}

/// Return the trigger directory's config and MCP status from this reload.
pub(crate) async fn reload_all_with_warnings(
    hub: &Arc<Hub>,
    cwd: &str,
    extra_warnings: Vec<String>,
) -> Result<(Config, Vec<String>, Vec<(String, String)>), String> {
    let cwd = reload_cwd(hub, cwd)?;
    let (pending, configs, warnings) = prepare_reload(hub, Some(&cwd), extra_warnings).await?;
    let cfg = configs[&cwd].clone();
    apply_pending(hub, &pending, &configs)?;
    let mcp = finish_reload(hub, &configs, Some(&cwd), &warnings);
    Ok((cfg, warnings, mcp))
}

fn reload_cwd(hub: &Hub, cwd: &str) -> Result<String, String> {
    let cwd = hub.effective_cwd(cwd);
    if !cwd.trim().is_empty() {
        return Ok(cwd);
    }
    std::env::current_dir()
        .map_err(|e| format!("Cannot determine working directory: {e}"))?
        .into_os_string()
        .into_string()
        .map_err(|_| "Working directory is not valid UTF-8.".into())
}

async fn prepare_reload(
    hub: &Arc<Hub>,
    trigger_cwd: Option<&str>,
    extra_warnings: Vec<String>,
) -> Result<(Vec<ReloadTicket>, BTreeMap<String, Config>, Vec<String>), String> {
    let mut cwds = Vec::new();
    if let Some(cwd) = trigger_cwd {
        cwds.push(cwd.to_owned());
    }
    let mut first = BTreeMap::new();
    for s in hub.sessions() {
        let before = ticket(&s, &s.lock());
        if !cwds.contains(&before.cwd) {
            cwds.push(before.cwd.clone());
        }
        first.insert(s.id.clone(), before);
    }
    if cwds.is_empty() {
        cwds.push(reload_cwd(hub, "")?);
    }

    let mut configs = BTreeMap::new();
    let mut warnings = Vec::new();
    push_unique_warnings(&mut warnings, &extra_warnings);
    for cwd in &cwds {
        let cfg = load_config(hub, cwd).await?;
        push_unique_warnings(&mut warnings, &cfg.warnings);
        configs.insert(cwd.clone(), cfg);
    }

    // Keep the original tickets across reads. Only new sessions need a snapshot.
    let mut pending = Vec::new();
    for s in hub.sessions() {
        let before = first.remove(&s.id).unwrap_or_else(|| ticket(&s, &s.lock()));
        pending.push(before);
    }
    for before in &pending {
        if !configs.contains_key(&before.cwd) {
            let cfg = load_config(hub, &before.cwd).await?;
            push_unique_warnings(&mut warnings, &cfg.warnings);
            configs.insert(before.cwd.clone(), cfg);
        }
    }
    #[cfg(test)]
    crate::hub::tests::pause_at("reload-planned");
    Ok((pending, configs, warnings))
}

fn apply_pending(
    hub: &Arc<Hub>,
    pending: &[ReloadTicket],
    configs: &BTreeMap<String, Config>,
) -> Result<(), String> {
    for before in pending {
        let s = &before.session;
        check_reload(hub, s, &s.lock(), before).map_err(|e| e.message)?;
    }

    // Preflight doesn't reserve sessions. Earlier writes cannot be rolled back.
    for (applied, before) in pending.iter().enumerate() {
        let s = &before.session;
        let cfg = configs[&before.cwd].clone();
        let (info_changed, explicit_changed) = {
            let mut st = s.lock();
            check_reload(hub, s, &st, before).map_err(|e| {
                if applied == 0 {
                    e.message
                } else {
                    format!("配置重载部分生效，请重试。{}", e.message)
                }
            })?;
            apply_reloaded_config(hub, &mut st, cfg)
        };
        if info_changed || explicit_changed {
            persist(hub, s);
            #[cfg(test)]
            crate::hub::tests::pause_at("reload-saved");
        }
    }
    Ok(())
}

fn finish_reload(
    hub: &Arc<Hub>,
    configs: &BTreeMap<String, Config>,
    summary_cwd: Option<&str>,
    warnings: &[String],
) -> Vec<(String, String)> {
    let mcp = hub.mcp.reconcile(configs, summary_cwd);
    hub.broadcast_config_changed(warnings.to_vec());
    mcp
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::attachments::{StateDir, state_dir};
    use crate::hub::tests::load_refs;
    use crate::session::user_message;
    use crate::store::{Store, w3_db};
    use final_probe::{arm, disk, pause};
    use ref_proto::{MessageSource, Request};
    use std::fs;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::sync::mpsc;
    use std::time::Instant;
    use tokio::sync::Notify;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Point {
        DbResult,
        ConfigWait,
        ConfigWork,
        WorkerDone,
        Installed,
        Applied,
        Watched,
        Started,
        Saving,
        Viewed,
        WatchReady,
        ConfigSkipped,
        Candidate,
        OtherWinner,
        Notified,
        ApplyEnter,
        WatchEnter,
        PersistEnter,
        WatchDone,
    }

    pub(crate) struct Probe {
        counts: [AtomicUsize; Point::WatchDone as usize + 1],
        pub(crate) expired: AtomicBool,
        changed: Notify,
        hold: Option<Point>,
        resume: Notify,
        tx: mpsc::SyncSender<()>,
        rx: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
    }

    pub(crate) struct Release(pub(crate) Arc<Probe>);

    impl Drop for Release {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    impl Probe {
        pub(crate) fn new(hold: Option<Point>) -> Arc<Self> {
            let (tx, rx) = mpsc::sync_channel(1);
            Arc::new(Self {
                counts: std::array::from_fn(|_| AtomicUsize::new(0)),
                expired: AtomicBool::new(false),
                changed: Notify::new(),
                hold,
                resume: Notify::new(),
                tx,
                rx: std::sync::Mutex::new(Some(rx)),
            })
        }

        pub(crate) fn install(hub: &Hub, hold: Option<Point>) -> Arc<Self> {
            let p = Self::new(hold);
            assert!(hub.w3_probe.set(p.clone()).is_ok());
            p
        }

        fn record(&self, point: Point) -> bool {
            let old = self.counts[point as usize].fetch_add(1, SeqCst);
            self.changed.notify_one();
            old == 0 && self.hold == Some(point)
        }

        pub(crate) fn hit(&self, point: Point) {
            self.record(point);
        }

        pub(crate) fn count(&self, point: Point) -> usize {
            self.counts[point as usize].load(SeqCst)
        }

        pub(crate) fn initializations(&self) -> [usize; 5] {
            [
                Point::Installed,
                Point::Applied,
                Point::Watched,
                Point::Started,
                Point::Saving,
            ]
            .map(|p| self.count(p))
        }

        // Calls across threads, independent of the winner's post-call markers.
        fn entries(&self) -> [usize; 3] {
            [Point::ApplyEnter, Point::WatchEnter, Point::PersistEnter].map(|p| self.count(p))
        }

        pub(crate) async fn reached(&self, point: Point, n: usize) {
            assert!(
                tokio::time::timeout(SESSION_STOP_WAIT, async {
                    loop {
                        let next = self.changed.notified();
                        if self.count(point) >= n {
                            break;
                        }
                        next.await;
                    }
                })
                .await
                .is_ok(),
                "probe timeout"
            );
        }

        pub(crate) async fn drive<F: Future + Unpin>(&self, work: &mut F, point: Point, n: usize) {
            tokio::select! {
                _ = self.reached(point, n) => {},
                _ = work => panic!("early completion"),
            }
        }

        pub(crate) async fn pause(&self, point: Point) {
            if self.record(point)
                && tokio::time::timeout(SESSION_STOP_WAIT, self.resume.notified())
                    .await
                    .is_err()
            {
                self.expired.store(true, SeqCst);
                panic!("async gate");
            }
        }

        pub(crate) fn pause_blocking(&self, point: Point) {
            if self.record(point) {
                let rx = self.rx.lock().expect("gate").take().expect("first");
                if rx.recv_timeout(SESSION_STOP_WAIT).is_err() {
                    self.expired.store(true, SeqCst);
                    panic!("worker gate");
                }
            }
            if matches!(point, Point::DbResult | Point::ConfigWork) {
                self.hit(Point::WorkerDone);
            }
        }

        pub(crate) fn release(&self) {
            self.resume.notify_one();
            let _ = self.tx.try_send(());
        }
    }

    pub(crate) async fn edits_free(hub: &Hub) -> bool {
        let mut fence = std::pin::pin!(hub.update.settle_edits());
        futures_util::poll!(&mut fence).is_ready()
    }

    // Keep the owning write waiter inside edits_free, never queued across samples.
    pub(crate) async fn load_state(
        hub: &Hub,
        x: &Session,
        c: &Conn,
    ) -> (bool, Option<usize>, usize, usize) {
        (
            edits_free(hub).await,
            load_refs(hub, &x.id),
            c.attach_slots.available_permits(),
            hub.attach_slots.available_permits(),
        )
    }

    pub(crate) fn check_cancelled(
        hub: &Hub,
        x: &Session,
        p: &Probe,
        starts: usize,
        clients: &[Arc<Conn>],
    ) {
        use ref_proto::ServerFrame;
        assert!(!p.expired.load(SeqCst));
        assert_eq!(p.initializations(), [0; 5]);
        assert_eq!(p.entries(), [0; 3]);
        assert_eq!(p.count(Point::Viewed), 0);
        assert_eq!(hub.mcp.counts()[1], starts);
        assert!(hub.session(&x.id).is_none());
        for c in clients {
            assert!(c.lock().fg.is_empty());
            assert!(c.lock().watch.is_empty());
            assert!(
                !c.out
                    .drain()
                    .iter()
                    .any(|f| matches!(f, ServerFrame::Event { .. } | ServerFrame::Response { .. }))
            );
        }
        assert!(hub.store.flush().is_ok());
        let saved = hub.store.load(&x.id).unwrap_or_else(|_| panic!("history"));
        let st = x.lock();
        assert!(saved.info.closed_at.is_some() && saved.info.closed_at == st.info.closed_at);
        assert!(
            saved.info.goal.is_none()
                && saved.messages.len() == 1
                && saved.messages[0].raw_text() == "keep"
        );
        assert!(saved.messages[0].id == st.messages[0].id);
    }

    #[derive(Clone, Copy)]
    enum Family {
        Ops,
        Reload,
    }

    impl Family {
        fn name(self, suffix: &str) -> String {
            let prefix = match self {
                Self::Ops => "ref-ops",
                Self::Reload => "ref-reload",
            };
            format!("{prefix}-{suffix}")
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum CleanupFault {
        Root,
        Collision,
        Identity,
        Busy,
        Queue,
        Ack,
        Exit,
        Deadline,
        Remove,
    }

    // Hard prerequisite: an isolated local checkout, no other same-user writers,
    // mount changes or concurrent renames. Path revalidation is NOT atomic unlink.
    fn pin(path: &Path) -> Result<Arc<StateDir>, CleanupFault> {
        if !path.is_absolute()
            || path.to_str().is_none()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(CleanupFault::Identity);
        }
        // Also reject sticky writable ancestors and the macOS symlink exceptions
        // accepted for ordinary data directories. Check from the root down.
        #[cfg(unix)]
        for part in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            use std::os::unix::fs::MetadataExt;
            let meta = part
                .symlink_metadata()
                .map_err(|_| CleanupFault::Identity)?;
            if !meta.is_dir() || meta.mode() & 0o022 != 0 {
                return Err(CleanupFault::Identity);
            }
        }
        state_dir(path).map_err(|_| CleanupFault::Identity)
    }

    fn same_dir(path: &Path, dir: &StateDir) -> Result<(), CleanupFault> {
        let fresh = pin(path)?;
        dir.verify().map_err(|_| CleanupFault::Identity)?;
        (fresh.id() == dir.id())
            .then_some(())
            .ok_or(CleanupFault::Identity)
    }

    fn mkdir(path: &Path) -> std::io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(path)
    }

    #[cfg(unix)]
    fn local_root(path: &Path) -> Result<(), CleanupFault> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::fd::AsRawFd;
            let dir = fs::File::open(path).map_err(|_| CleanupFault::Root)?;
            let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
            // SAFETY: the descriptor is live, and the output is read only on success.
            let info = unsafe {
                if libc::fstatfs(dir.as_raw_fd(), info.as_mut_ptr()) != 0 {
                    return Err(CleanupFault::Root);
                }
                info.assume_init()
            };
            #[cfg(target_os = "linux")]
            let local = [
                libc::EXT4_SUPER_MAGIC as u32,
                libc::XFS_SUPER_MAGIC as u32,
                libc::BTRFS_SUPER_MAGIC as u32,
                libc::TMPFS_MAGIC as u32,
                libc::OVERLAYFS_SUPER_MAGIC as u32,
            ]
            .contains(&(info.f_type as u32));
            #[cfg(target_os = "macos")]
            let local = info.f_flags & libc::MNT_LOCAL as u32 != 0;
            if local {
                return Ok(());
            }
        }
        Err(CleanupFault::Root)
    }

    #[cfg(windows)]
    pub(crate) use crate::attachments::tests::fixture_temp as scratch_dir;

    #[cfg(unix)]
    pub(crate) fn scratch_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target/tmp")
    }

    #[cfg(windows)]
    fn fixture_parent() -> Result<(PathBuf, Arc<StateDir>), CleanupFault> {
        let root = scratch_dir();
        let parent = pin(&root).map_err(|_| CleanupFault::Root)?;
        Ok((root, parent))
    }

    #[cfg(unix)]
    fn fixture_parent() -> Result<(PathBuf, Arc<StateDir>), CleanupFault> {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        if !manifest.ends_with("crates/server") {
            return Err(CleanupFault::Root);
        }
        let mut root = manifest
            .parent()
            .and_then(Path::parent)
            .ok_or(CleanupFault::Root)?
            .to_owned();
        let mut parent = pin(&root).map_err(|_| CleanupFault::Root)?;
        local_root(&root)?;
        for name in ["target", "tmp"] {
            same_dir(&root, &parent)?;
            root.push(name);
            if let Err(e) = mkdir(&root)
                && e.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(CleanupFault::Root);
            }
            let next = pin(&root).map_err(|_| CleanupFault::Root)?;
            if next.id().0 != parent.id().0 {
                return Err(CleanupFault::Root);
            }
            parent = next;
        }
        Ok((root, parent))
    }

    #[cfg(windows)]
    fn single_file(
        info: &windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION,
        volume: u64,
    ) -> bool {
        use windows_sys::Win32::Storage::FileSystem::*;
        info.dwVolumeSerialNumber != 0
            && u64::from(info.dwVolumeSerialNumber) == volume
            && (info.nFileIndexHigh != 0 || info.nFileIndexLow != 0)
            && info.dwFileAttributes
                & (FILE_ATTRIBUTE_DIRECTORY
                    | FILE_ATTRIBUTE_REPARSE_POINT
                    | FILE_ATTRIBUTE_DEVICE
                    | FILE_ATTRIBUTE_OFFLINE
                    | FILE_ATTRIBUTE_RECALL_ON_OPEN
                    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
                == 0
            && info.nNumberOfLinks == 1
    }

    // Never follow a child into another tree. Bind mounts on the same device
    // must also be excluded by the isolated namespace prerequisite above.
    fn check_tree(path: &Path, volume: u64) -> Result<(), CleanupFault> {
        for entry in fs::read_dir(path).map_err(|_| CleanupFault::Identity)? {
            let entry = entry.map_err(|_| CleanupFault::Identity)?;
            let child = entry.path();
            let meta = child
                .symlink_metadata()
                .map_err(|_| CleanupFault::Identity)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.dev() != volume || (meta.is_file() && meta.nlink() != 1) {
                    return Err(CleanupFault::Identity);
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::{
                    fs::{MetadataExt, OpenOptionsExt},
                    io::AsRawHandle,
                };
                use windows_sys::Win32::Storage::FileSystem::*;
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(CleanupFault::Identity);
                }
                if meta.is_file() {
                    // pin() requires an exact local DOS directory on NTFS. Open its
                    // enumerated child verbatim and reject any change of spelling.
                    let parent = path.to_str().ok_or(CleanupFault::Identity)?;
                    let name = entry.file_name();
                    let name = name.to_str().ok_or(CleanupFault::Identity)?;
                    if name.contains(['\\', '/', ':', '\0']) || name.ends_with(['.', ' ']) {
                        return Err(CleanupFault::Identity);
                    }
                    let expected = format!(r"\\?\{parent}\{name}");
                    let file = fs::File::options()
                        .access_mode(FILE_READ_ATTRIBUTES)
                        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                        .open(&expected)
                        .map_err(|_| CleanupFault::Identity)?;
                    let handle = file.as_raw_handle();
                    let mut info = BY_HANDLE_FILE_INFORMATION::default();
                    let mut actual = vec![0u16; 32768];
                    // SAFETY: file owns the live handle and both outputs are writable
                    // for their declared sizes (the name capacity is in UTF-16 units).
                    let len = unsafe {
                        if GetFileType(handle) != FILE_TYPE_DISK
                            || GetFileInformationByHandle(handle, &mut info) == 0
                        {
                            return Err(CleanupFault::Identity);
                        }
                        GetFinalPathNameByHandleW(
                            handle,
                            actual.as_mut_ptr(),
                            actual.len() as u32,
                            VOLUME_NAME_DOS | FILE_NAME_NORMALIZED,
                        ) as usize
                    };
                    if len == 0
                        || len >= actual.len()
                        || !actual[..len].iter().copied().eq(expected.encode_utf16())
                        || !single_file(&info, volume)
                    {
                        return Err(CleanupFault::Identity);
                    }
                }
            }
            if meta.is_dir() {
                if pin(&child)?.id().0 != volume {
                    return Err(CleanupFault::Identity);
                }
                check_tree(&child, volume)?;
            } else if !meta.is_file() {
                return Err(CleanupFault::Identity);
            }
        }
        Ok(())
    }

    fn absent(path: &Path) -> bool {
        path.symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    }

    #[derive(Default)]
    struct SetupState {
        created: OnceLock<PathBuf>,
        attempts: AtomicUsize,
        result: OnceLock<Result<(), CleanupFault>>,
    }

    #[derive(Default)]
    struct CleanupClock(OnceLock<Instant>);

    impl CleanupClock {
        fn deadline(&self) -> Instant {
            *self.0.get_or_init(|| Instant::now() + SESSION_STOP_WAIT)
        }
    }

    // Losing a handle (including unwinding through a handshake) must NOT be
    // confused with observing task completion. No automatic decrement on Drop.
    #[must_use]
    pub(crate) struct TaskMark(Arc<AtomicUsize>);

    impl TaskMark {
        pub(crate) fn reaped(self) {
            assert!(self.0.fetch_sub(1, SeqCst) > 0, "fixture task accounting");
        }
    }

    enum AckCut {
        Off,
        Armed,
        Parked(std::sync::Mutex<mpsc::Receiver<Result<(), String>>>),
    }

    struct OwnedLeaf {
        root: PathBuf,
        parent: Arc<StateDir>,
        path: PathBuf,
        leaf: Option<Arc<StateDir>>,
        ready: bool,
        watch: Option<w3_db::Watch>,
        store: Option<Store>,
        shutdown: Option<tokio_util::sync::CancellationToken>,
        busy: AtomicBool,
        tasks: Arc<AtomicUsize>,
        clock: Arc<CleanupClock>,
        ack_cut: AckCut,
        acked: bool,
        spent: bool,
        state: Option<Arc<SetupState>>,
    }

    fn claim_leaf(
        parent: &Arc<StateDir>,
        root: &Path,
        family: Family,
        suffix: &str,
    ) -> Result<OwnedLeaf, CleanupFault> {
        if suffix.len() != 32
            || !suffix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(CleanupFault::Identity);
        }
        same_dir(root, parent)?;
        let path = root.join(family.name(suffix));
        let root = root.to_owned();
        let tasks = Arc::new(AtomicUsize::new(0));
        let clock = Arc::new(CleanupClock::default());
        mkdir(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => CleanupFault::Collision,
            _ => CleanupFault::Root,
        })?;
        let mut owner = OwnedLeaf {
            root,
            parent: parent.clone(),
            path,
            leaf: None,
            ready: false,
            watch: None,
            store: None,
            shutdown: None,
            busy: AtomicBool::new(false),
            tasks,
            clock,
            ack_cut: AckCut::Off,
            acked: false,
            spent: false,
            state: None,
        };
        owner.leaf = Some(pin(&owner.path)?);
        owner.verify()?;
        if fs::read_dir(&owner.path)
            .map_err(|_| CleanupFault::Identity)?
            .next()
            .is_some()
        {
            return Err(CleanupFault::Identity);
        }
        owner.ready = true;
        Ok(owner)
    }

    impl OwnedLeaf {
        fn new(family: Family) -> Result<Self, CleanupFault> {
            let (root, parent) = fixture_parent()?;
            for _ in 0..8 {
                match claim_leaf(&parent, &root, family, &crate::util::random_hex(32)) {
                    Err(CleanupFault::Collision) => continue,
                    result => return result,
                }
            }
            Err(CleanupFault::Collision)
        }

        fn verify(&self) -> Result<(), CleanupFault> {
            let leaf = self.leaf.as_ref().ok_or(CleanupFault::Identity)?;
            if self.path.parent() != Some(self.root.as_path()) || self.parent.id().0 != leaf.id().0
            {
                return Err(CleanupFault::Identity);
            }
            same_dir(&self.root, &self.parent)?;
            same_dir(&self.path, leaf)
        }

        fn finish(&mut self, d: Instant) -> Result<(), CleanupFault> {
            if std::mem::replace(&mut self.spent, true) {
                return Err(CleanupFault::Busy);
            }
            if let Some(state) = &self.state {
                state.attempts.fetch_add(1, SeqCst);
            }
            let result = self.retire(d);
            if let Some(state) = &self.state {
                let _ = state.result.set(result);
            }
            result
        }

        fn in_use(&self) -> bool {
            self.busy.load(SeqCst) || self.tasks.load(SeqCst) != 0
        }

        fn retire(&mut self, d: Instant) -> Result<(), CleanupFault> {
            if let Some(stop) = self.shutdown.take() {
                stop.cancel();
            }
            if !self.ready {
                return Err(CleanupFault::Identity);
            }
            if self.in_use() {
                return Err(CleanupFault::Busy);
            }
            if let Some(store) = self.store.take() {
                if Instant::now() >= d {
                    return Err(CleanupFault::Deadline);
                }
                let reply = store.w3_queue_close().map_err(|_| CleanupFault::Queue)?;
                drop(store);
                let reply = match self.ack_cut {
                    AckCut::Off => reply,
                    AckCut::Armed => {
                        // Only the observer gets the real reply. The owner sees disconnect.
                        self.ack_cut = AckCut::Parked(std::sync::Mutex::new(reply));
                        let (tx, rx) = mpsc::channel();
                        drop(tx);
                        rx
                    }
                    AckCut::Parked(_) => return Err(CleanupFault::Busy),
                };
                if !matches!(w3_db::receive_before(&reply, d), Ok(Ok(()))) {
                    return Err(CleanupFault::Ack);
                }
                self.acked = true;
            }
            // If Hub construction unwound before returning a Store, the original
            // generation must still have started and retired by natural disconnect.
            if let Some(watch) = &mut self.watch
                && !watch.wait_until(d)
            {
                return Err(CleanupFault::Exit);
            }
            if Instant::now() >= d {
                return Err(CleanupFault::Deadline);
            }
            self.verify()?;
            check_tree(&self.path, self.parent.id().0)?;
            self.verify()?;
            // Windows pins deny delete sharing. Keep the parent pinned throughout.
            drop(self.leaf.take());
            if Instant::now() >= d {
                return Err(CleanupFault::Deadline);
            }
            fs::remove_dir_all(&self.path).map_err(|_| CleanupFault::Remove)?;
            if !absent(&self.path) {
                return Err(CleanupFault::Remove);
            }
            if Instant::now() >= d {
                return Err(CleanupFault::Deadline);
            }
            Ok(())
        }
    }

    impl Drop for OwnedLeaf {
        fn drop(&mut self) {
            if self.spent {
                return;
            }
            if let Err(fault) = self.finish(self.clock.deadline()) {
                if self.ready && !std::thread::panicking() {
                    panic!("fixture cleanup: {fault:?}");
                }
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "fixture cleanup: {fault:?}");
            }
        }
    }

    // Drop order matters: no strong Hub or Store sender while waiting for retirement.
    #[must_use]
    pub(crate) struct FixtureHub {
        inner: Arc<Hub>,
        owner: OwnedLeaf,
    }

    impl std::ops::Deref for FixtureHub {
        type Target = Arc<Hub>;
        fn deref(&self) -> &Arc<Hub> {
            &self.inner
        }
    }

    impl FixtureHub {
        pub(crate) fn task(&self) -> TaskMark {
            self.owner.tasks.fetch_add(1, SeqCst);
            TaskMark(self.owner.tasks.clone())
        }

        fn connect(&self) -> rusqlite::Connection {
            self.owner.verify().expect("fixture identity");
            assert!(
                !self.owner.busy.swap(true, SeqCst),
                "fixture connection busy"
            );
            rusqlite::Connection::open_with_flags(
                &self.store.path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            )
            .unwrap_or_else(|_| panic!("fixture connection"))
        }

        // Leave busy set on a failed/unobserved close, even if rusqlite retries on Drop.
        pub(crate) fn close_db(&self, db: rusqlite::Connection) {
            let ours = db
                .path()
                .is_some_and(|p| Path::new(p) == self.store.path.as_path());
            if db.close().is_ok() && ours && self.owner.busy.load(SeqCst) {
                self.owner.busy.store(false, SeqCst);
            } else if !std::thread::panicking() {
                panic!("fixture connection close");
            }
        }
    }

    struct PendingDb<'a> {
        hub: &'a FixtureHub,
        db: Option<rusqlite::Connection>,
    }

    impl Drop for PendingDb<'_> {
        fn drop(&mut self) {
            if let Some(db) = self.db.take() {
                self.hub.close_db(db);
            }
        }
    }

    fn open_fixture(mut owner: OwnedLeaf, opts: crate::HubOptions) -> FixtureHub {
        // Unknown contents or options invalidate the namespace assumption; retain
        // rather than sweeping an unexpected import even on the unwind path.
        assert!(!owner.busy.swap(true, SeqCst), "fixture busy");
        assert!(
            owner.path == opts.data_dir
                && opts.home.is_none()
                && opts.config_dir.is_none()
                && opts.state_dir.is_none()
                && opts.sandbox_cwd.is_none(),
            "fixture options"
        );
        assert!(
            owner.ready && !owner.spent && owner.watch.is_none(),
            "fixture stage"
        );
        owner.verify().expect("fixture identity");
        check_tree(&owner.path, owner.parent.id().0).expect("fixture contents");
        for entry in fs::read_dir(&owner.path).unwrap_or_else(|_| panic!("fixture contents")) {
            let entry = entry.unwrap_or_else(|_| panic!("fixture entry"));
            assert!(
                entry.file_name() == ".attachments.lock"
                    && fs::read_dir(entry.path()).is_ok_and(|mut dir| dir.next().is_none()),
                "unexpected fixture contents"
            );
        }
        owner.watch = Some(w3_db::arm(&owner.path).expect("fixture watch"));
        owner.busy.store(false, SeqCst);
        let inner = Hub::new(opts);
        owner.store = Some(inner.store.clone());
        owner.shutdown = Some(inner.shutdown.clone());
        assert!(
            inner.store.path == owner.path.join("ref.db"),
            "fixture store"
        );
        FixtureHub { inner, owner }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SetupPoint {
        Leaf,
        LockDir,
        Hub,
        Session,
        Closed,
        Connected,
        FirstReload,
    }

    #[derive(Default)]
    struct SetupCut {
        target: Option<SetupPoint>,
        unwind: bool,
        hit: AtomicBool,
        reached: Notify,
        state: Option<Arc<SetupState>>,
    }

    impl SetupCut {
        fn claim(&self, family: Family) -> OwnedLeaf {
            let mut owner = OwnedLeaf::new(family).expect("fixture leaf");
            if let Some(state) = &self.state {
                assert!(state.created.set(owner.path.clone()).is_ok());
                owner.state = Some(state.clone());
            }
            owner
        }

        async fn at(&self, point: SetupPoint) {
            if self.target == Some(point) {
                assert!(!self.hit.swap(true, SeqCst));
                if self.unwind {
                    std::panic::resume_unwind(Box::new(point));
                }
                self.reached.notify_one();
                std::future::pending::<()>().await;
            }
        }
    }

    // An adversarial case runs inside its own claimed container. Even the outer
    // owner must not reclaim anything after a failed proof or a test panic.
    fn container() -> OwnedLeaf {
        let outer = OwnedLeaf::new(Family::Ops).expect("fixture container");
        outer.busy.store(true, SeqCst);
        outer
    }

    fn release_container(outer: OwnedLeaf) {
        outer.verify().expect("container identity");
        outer.busy.store(false, SeqCst);
    }

    #[cfg(unix)]
    fn entry_id(path: &Path) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt;
        let meta = path
            .symlink_metadata()
            .unwrap_or_else(|_| panic!("entry identity"));
        (meta.dev(), meta.ino())
    }

    #[cfg(windows)]
    fn entry_id(path: &Path) -> (u64, u64) {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::*;
        let f = fs::File::options()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()
            .expect("entry handle");
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle and the writable output are live for the call.
        assert!(unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } != 0);
        let id = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        assert!(info.dwVolumeSerialNumber != 0 && id != 0);
        (info.dwVolumeSerialNumber.into(), id)
    }

    #[test]
    fn fixture_rejects_occupied_leaf() {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_NORMAL,
            };
            let mut info = BY_HANDLE_FILE_INFORMATION {
                dwVolumeSerialNumber: 7,
                nFileIndexLow: 1,
                dwFileAttributes: FILE_ATTRIBUTE_NORMAL,
                nNumberOfLinks: 1,
                ..Default::default()
            };
            assert!(single_file(&info, 7));
            info.nNumberOfLinks = 2;
            assert!(!single_file(&info, 7));
        }
        for family in [Family::Ops, Family::Reload] {
            let outer = container();
            let parent = outer.leaf.as_ref().expect("container");
            let root = &outer.path;
            let claim = |s: &str| claim_leaf(parent, root, family, s);
            let names = ["0", "1", "2", "3", "4", "5"].map(|s| s.repeat(32));
            let [empty, full, file, link, fresh, raced] =
                names.each_ref().map(|s| root.join(family.name(s)));
            assert!(mkdir(&empty).is_ok() && mkdir(&full).is_ok());
            let target = OwnedLeaf::new(Family::Reload).expect("link target");
            let files = [
                file.clone(),
                full.join("sentinel"),
                full.join("ref.db"),
                full.join(".attachments.lock"),
                target.path.join("sentinel"),
            ];
            let ids = files.each_ref().map(|p| {
                assert!(fs::write(p, b"unchanged").is_ok());
                entry_id(p)
            });
            let before = [pin(&empty).unwrap(), pin(&full).unwrap()];
            #[cfg(unix)]
            let linked = std::os::unix::fs::symlink(&target.path, &link);
            #[cfg(windows)]
            let linked = std::os::windows::fs::symlink_dir(&target.path, &link);
            assert!(linked.is_ok(), "fixture link capability required");
            let link_id = entry_id(&link);
            for suffix in &names[..4] {
                assert!(matches!(claim(suffix), Err(CleanupFault::Collision)));
            }
            assert!(matches!(claim("../bad"), Err(CleanupFault::Identity)));
            let mut won = claim(&names[4]).expect("new name");
            assert!(won.finish(Instant::now() + SESSION_STOP_WAIT).is_ok() && absent(&fresh));
            drop(won);
            // Keep both results until both attempts have completed.
            let (a, b) = std::thread::scope(|scope| {
                let thread = scope.spawn(|| claim(&names[5]));
                let b = claim(&names[5]);
                (thread.join().unwrap_or_else(|_| panic!("claim worker")), b)
            });
            let mut winner = match (a, b) {
                (Ok(w), Err(CleanupFault::Collision)) | (Err(CleanupFault::Collision), Ok(w)) => w,
                _ => panic!("fixture exclusivity"),
            };
            assert!(winner.finish(Instant::now() + SESSION_STOP_WAIT).is_ok() && absent(&raced));
            drop(winner);
            assert!(same_dir(&empty, &before[0]).is_ok() && same_dir(&full, &before[1]).is_ok());
            for (p, id) in files.iter().zip(ids) {
                assert!(
                    entry_id(p) == id && fs::read(p).is_ok_and(|v| v.as_slice() == b"unchanged")
                );
            }
            for (dir, n) in [(&empty, 0), (&full, 3), (&target.path, 1)] {
                assert!(fs::read_dir(dir).is_ok_and(|entries| entries.count() == n));
            }
            assert!(target.verify().is_ok() && outer.verify().is_ok());
            assert!(
                entry_id(&link) == link_id && fs::read_link(&link).is_ok_and(|p| p == target.path)
            );
            #[cfg(unix)]
            assert!(fs::remove_file(&link).is_ok());
            #[cfg(windows)]
            assert!(fs::remove_dir(&link).is_ok());
            drop(before);
            drop(target);
            release_container(outer);
        }
    }

    #[test]
    fn fixture_refuses_replaced_identity() {
        let outer = container();
        let parent = outer.leaf.as_ref().expect("container");
        let mut original = claim_leaf(parent, &outer.path, Family::Ops, &"a".repeat(32)).unwrap();
        let path = original.path.clone();
        let old_id = original.leaf.as_ref().unwrap().id();
        let moved = outer.path.join("moved");
        assert!(fs::write(path.join("keep"), b"original").is_ok());
        #[cfg(unix)]
        let (old, replacement) = {
            assert!(fs::rename(&path, &moved).is_ok() && mkdir(&path).is_ok());
            (moved, path)
        };
        #[cfg(windows)]
        let (old, replacement) = {
            assert!(fs::rename(&path, &moved).is_err() && absent(&moved));
            assert!(mkdir(&moved).is_ok());
            original.path = moved.clone(); // wrong pairing despite the rename denial
            (path, moved)
        };
        let other = pin(&replacement).unwrap();
        assert!(
            old_id != other.id() && fs::write(replacement.join("keep"), b"replacement").is_ok()
        );
        assert_eq!(
            original.finish(Instant::now() + SESSION_STOP_WAIT),
            Err(CleanupFault::Identity)
        );
        assert!(original.spent && pin(&old).unwrap().id() == old_id);
        assert!(same_dir(&replacement, &other).is_ok());
        assert!(fs::read(old.join("keep")).is_ok_and(|v| v.as_slice() == b"original"));
        assert!(fs::read(replacement.join("keep")).is_ok_and(|v| v.as_slice() == b"replacement"));
        drop((original, other));
        release_container(outer);
    }

    #[tokio::test]
    async fn fixture_owns_partial_setup() {
        use SetupPoint::*;
        use futures_util::FutureExt;
        let check = |state: &SetupState| {
            assert_eq!(state.attempts.load(SeqCst), 1);
            assert_eq!(state.result.get(), Some(&Ok(())));
            assert!(absent(state.created.get().expect("fixture created")));
        };
        for point in [Leaf, LockDir, Hub, Session, Closed, Connected, FirstReload] {
            for unwind in [false, true] {
                let state = Arc::new(SetupState::default());
                let cut = SetupCut {
                    target: Some(point),
                    unwind,
                    state: Some(state.clone()),
                    ..Default::default()
                };
                let mut setup = Box::pin(async {
                    if point == FirstReload {
                        drop(reload_at(true, &cut).await);
                    } else {
                        let (hub, _, db) = barrier_at(false, true, &cut).await;
                        hub.close_db(db);
                    }
                });
                if unwind {
                    let result = std::panic::AssertUnwindSafe(setup).catch_unwind().await;
                    assert!(result.is_err_and(|p| p.downcast_ref::<SetupPoint>() == Some(&point)));
                } else {
                    tokio::select! {
                        _ = cut.reached.notified() => {}
                        _ = &mut setup => panic!("missing setup cut"),
                        _ = tokio::time::sleep(SESSION_STOP_WAIT) => panic!("setup timeout"),
                    }
                    assert_eq!(state.attempts.load(SeqCst), 0);
                    drop(setup);
                }
                assert!(cut.hit.load(SeqCst));
                check(&state);
            }
        }
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let normal = |case: &str,
                      state: &SetupState,
                      shared: Option<bool>,
                      expected: bool,
                      released: bool| {
            let attempts = state.attempts.load(SeqCst);
            let cleaned = state.result.get() == Some(&Ok(()));
            let created = state.created.get();
            let gone = created.is_some_and(|path| absent(path));
            assert!(
                shared == Some(expected) && released && attempts == 1 && cleaned && gone,
                "{case}: shared={shared:?} released={released} attempts={attempts} cleaned={cleaned} created={} gone={gone}",
                created.is_some()
            );
        };
        for mode in [false, true] {
            let ops = Arc::new(SetupState::default());
            let cut = SetupCut {
                state: Some(ops.clone()),
                ..Default::default()
            };
            let (hub, s) = fixture_at(mode, &cut).await;
            let shared = hub.store.reference_lease().ok();
            let released = catch_unwind(AssertUnwindSafe(move || {
                drop(s);
                drop(hub);
            }))
            .is_ok();
            normal(
                if mode { "Ops TextOnly" } else { "Ops Shared" },
                &ops,
                shared,
                !mode,
                released,
            );

            // Reload's batch flag changes the seed, not the lease.
            let reload = Arc::new(SetupState::default());
            let cut = SetupCut {
                state: Some(reload.clone()),
                ..Default::default()
            };
            let f = reload_at(mode, &cut).await;
            let shared = f.hub.store.reference_lease().ok();
            let released = catch_unwind(AssertUnwindSafe(move || drop(f))).is_ok();
            normal(
                if mode {
                    "Reload batch"
                } else {
                    "Reload nonbatch"
                },
                &reload,
                shared,
                true,
                released,
            );
        }
    }

    #[test]
    fn fixture_wait_requires_ack_and_exit() {
        use w3_db::receive_before;
        let (tx, rx) = mpsc::channel();
        tx.send(()).unwrap();
        assert!(receive_before(&rx, Instant::now()).is_err());
        assert!(receive_before(&rx, Instant::now() + SESSION_STOP_WAIT).is_ok());
        let first = receive_before(&rx, Instant::now() + Duration::from_millis(10));
        tx.send(()).unwrap();
        assert!(first.is_err() && rx.try_recv().is_ok());
        drop(tx);
        assert!(receive_before(&rx, Instant::now() + SESSION_STOP_WAIT).is_err());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|_| panic!("runtime"));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rt.block_on(async {
                let outer = container();
                let child = claim_leaf(
                    outer.leaf.as_ref().unwrap(),
                    &outer.path,
                    Family::Ops,
                    &"b".repeat(32),
                )
                .unwrap();
                let mut opts = crate::HubOptions::new(child.path.clone());
                opts.home = None;
                opts.config_loader = Arc::new(|_| Config::default());
                let FixtureHub { inner, mut owner } = open_fixture(child, opts);
                assert!(inner.store.reference_lease().is_ok());
                assert!(w3_db::arm(&owner.path).is_err());
                let held = inner.store.clone();
                drop(inner);
                let first = owner.finish(Instant::now() + Duration::from_millis(500));
                assert_eq!(first, Err(CleanupFault::Exit));
                assert!(owner.acked && owner.verify().is_ok());
                drop(held);
                assert!(
                    owner
                        .watch
                        .as_mut()
                        .unwrap()
                        .wait_until(Instant::now() + SESSION_STOP_WAIT)
                );
                assert!(owner.verify().is_ok() && first.is_err());
                assert_eq!(
                    owner.finish(Instant::now() + SESSION_STOP_WAIT),
                    Err(CleanupFault::Busy)
                );
                let path = owner.path.clone();
                let id = owner.leaf.as_ref().unwrap().id();
                drop(owner);
                assert!(pin(&path).unwrap().id() == id);
                release_container(outer);

                // Conversely, a real exit cannot replace the owner's missing Close receipt.
                let outer = container();
                let child = claim_leaf(
                    outer.leaf.as_ref().unwrap(),
                    &outer.path,
                    Family::Ops,
                    &"c".repeat(32),
                )
                .unwrap();
                let mut opts = crate::HubOptions::new(child.path.clone());
                opts.home = None;
                opts.config_loader = Arc::new(|_| Config::default());
                let FixtureHub { inner, mut owner } = open_fixture(child, opts);
                owner.ack_cut = AckCut::Armed;
                assert!(inner.store.reference_lease().is_ok());
                assert!(w3_db::arm(&owner.path).is_err());
                drop(inner);
                let d = Instant::now() + Duration::from_millis(500);
                let first = owner.finish(d);
                assert_eq!(first, Err(CleanupFault::Ack));
                assert!(owner.spent && !owner.acked && owner.verify().is_ok());
                let AckCut::Parked(reply) = &mut owner.ack_cut else {
                    panic!("missing Close receiver");
                };
                let answered = reply
                    .get_mut()
                    .is_ok_and(|rx| matches!(receive_before(rx, d), Ok(Ok(()))));
                let exited = owner.watch.as_mut().unwrap().wait_until(d);
                assert!(
                    answered && exited,
                    "Close answered={answered} exited={exited}"
                );
                assert_eq!(owner.finish(d), Err(CleanupFault::Busy));
                assert!(first == Err(CleanupFault::Ack) && !owner.acked && owner.verify().is_ok());
                let path = owner.path.clone();
                let id = owner.leaf.as_ref().unwrap().id();
                drop(owner);
                assert!(pin(&path).unwrap().id() == id);
                release_container(outer);
            })
        }));
        rt.shutdown_timeout(SESSION_STOP_WAIT);
        assert!(result.is_ok(), "fixture exit witness");
    }

    thread_local! {
        pub(super) static SAVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        static PAUSE: std::cell::RefCell<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn after_snapshot() {
        if let Some((paused, resume)) = PAUSE.take() {
            paused.send(()).unwrap();
            resume.recv_timeout(SESSION_STOP_WAIT).unwrap();
        }
    }

    pub(crate) async fn fixture(text_only: bool) -> (FixtureHub, Arc<Session>) {
        fixture_at(text_only, &SetupCut::default()).await
    }

    async fn fixture_at(text_only: bool, cut: &SetupCut) -> (FixtureHub, Arc<Session>) {
        fixture_at_with(text_only, cut, Arc::new(|_| Config::default())).await
    }

    pub(crate) async fn fixture_with(
        text_only: bool,
        loader: crate::hub::ConfigLoader,
    ) -> (FixtureHub, Arc<Session>) {
        fixture_at_with(text_only, &SetupCut::default(), loader).await
    }

    async fn fixture_at_with(
        text_only: bool,
        cut: &SetupCut,
        loader: crate::hub::ConfigLoader,
    ) -> (FixtureHub, Arc<Session>) {
        let owner = cut.claim(Family::Ops);
        cut.at(SetupPoint::Leaf).await;
        let dir = owner.path.clone();
        if text_only {
            assert!(
                mkdir(&dir.join(".attachments.lock")).is_ok(),
                "fixture lock"
            );
            cut.at(SetupPoint::LockDir).await;
        }
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        opts.config_loader = loader;
        let hub = open_fixture(owner, opts);
        cut.at(SetupPoint::Hub).await;
        let options = CreateOpts {
            cwd: dir.to_str().expect("fixture cwd").into(),
            agent: None,
            model: None,
            name: None,
            unique_suffix: false,
            parent: None,
            must_report: false,
            goal: None,
        };
        let s = create_session(&hub, options)
            .await
            .unwrap_or_else(|_| panic!("create"));
        cut.at(SetupPoint::Session).await;
        s.lock()
            .messages
            .push(user_message(MessageSource::Human, "keep".into(), vec![]));
        (hub, s)
    }

    pub(crate) fn attach_req(s: &Session, foreground: bool) -> Request {
        Request::Attach {
            session_id: s.id.clone(),
            foreground,
            limit: None,
            goal: None,
        }
    }

    fn switch_config(cwd: &Path) -> Config {
        use ref_config::{AgentConfig, ModelConfig, ProviderConfig, ProxyConfig};
        let mut cfg = Config {
            project_root: Some(cwd.to_owned()),
            default_agent: "build".into(),
            proxy: ProxyConfig::Direct,
            model: ModelRef::parse("test/fixed"),
            ..Default::default()
        };
        for name in ["build", "worker", "review", "audit"] {
            cfg.agents.insert(
                name.into(),
                AgentConfig {
                    name: name.into(),
                    ..Default::default()
                },
            );
        }
        let mut provider = ProviderConfig {
            proxy: ProxyConfig::Direct,
            ..Default::default()
        };
        provider.models.insert(
            "fixed".into(),
            ModelConfig {
                key: "fixed".into(),
                ..Default::default()
            },
        );
        cfg.providers.insert("test".into(), provider);
        cfg
    }

    // Flush orders the commands, not their success. Keep both SELECTs in one
    // fresh read transaction, and close the fixture connection before returning.
    fn switch_disk(hub: &FixtureHub, sid: &str) -> Rows {
        assert!(hub.store.flush().is_ok(), "switch FIFO");
        switch_read(hub, sid)
    }

    // Safe while the DB thread is parked: no access to the Store FIFO.
    fn switch_read(hub: &FixtureHub, sid: &str) -> Rows {
        let pending = PendingDb {
            hub,
            db: Some(hub.connect()),
        };
        let db = pending.db.as_ref().expect("switch reader");
        assert!(
            db.busy_timeout(Duration::from_millis(500)).is_ok(),
            "switch busy limit"
        );
        let tx = db
            .unchecked_transaction()
            .unwrap_or_else(|_| panic!("switch read begin"));
        let rows = disk(&tx, sid);
        assert!(tx.commit().is_ok(), "switch read commit");
        rows
    }

    fn switch_events(conn: &Conn, sid: &str) -> Vec<SessionEvent> {
        use ref_proto::ServerFrame;
        assert!(
            !conn.kill.is_cancelled() && !conn.out.overflow.load(SeqCst),
            "switch connection"
        );
        conn.out
            .drain()
            .into_iter()
            .filter_map(|frame| match frame {
                ServerFrame::Event { session_id, event } if session_id == sid => Some(event),
                ServerFrame::Event { .. } | ServerFrame::Toast { .. } => {
                    panic!("switch unexpected frame")
                }
                _ => None,
            })
            .collect()
    }

    fn switch_live(
        hub: &FixtureHub,
        s: &Arc<Session>,
        conn: &Conn,
        base: &Arc<TextBase>,
        agent: &str,
        open: bool,
    ) -> Frozen {
        use crate::session::MidLocation;
        assert!(
            registered(hub, s) && !hub.shutdown.is_cancelled(),
            "switch registration"
        );
        {
            let c = conn.lock();
            assert!(
                c.hello
                    && !c.readonly
                    && !c.watch_all
                    && c.watch.is_empty()
                    && c.fg.len() == 1
                    && c.fg.contains(&s.id),
                "switch foreground"
            );
        }
        let st = s.lock();
        let mut info = st.info.clone();
        assert!(
            info.live
                && info.id == s.id
                && info.attached == 1
                && info.agent == agent
                && info.closed_at.is_none()
                && !st.closed
                && info.status == SessionStatus::Idle
                && info.busy_since.is_none()
                && info.last_error.is_none()
                && st.run.is_none()
                && st.last_run_id.is_none()
                && st.agent_switch.is_some() == open,
            "switch live"
        );
        assert!(
            hub.owner.path.to_str() == Some(info.cwd.as_str())
                && st.cfg.as_ref() == &switch_config(&hub.owner.path)
                && st.cfg.model.as_ref() == Some(&info.model)
                && !st.model_explicit,
            "switch route"
        );
        assert!(
            Arc::ptr_eq(&st.text_base, base)
                && st.window_start_seq == 0
                && base.floor() == 0
                && base.id_floor() == 0
                && !st.history_barrier
                && st.dup_anchor.is_none()
                && st.queue.is_empty()
                && !update_held(hub, s, &st)
                && st
                    .messages
                    .iter()
                    .enumerate()
                    .all(|(i, m)| st.unique_mid(&m.id) == Some(MidLocation::Message(i))),
            "switch positions"
        );
        info.live = false;
        info.attached = 0;
        Frozen {
            info,
            reported: st.reported,
            context_notice: st.context_notice,
            model_explicit: st.model_explicit,
            messages: st.messages.clone(),
            queue: vec![],
        }
    }

    async fn switch_attach(
        hub: &FixtureHub,
        conn: &Arc<Conn>,
        original: &Arc<Session>,
        want: &Frozen,
    ) -> Arc<Session> {
        use serde_json::json;
        let reply = crate::api::handle(hub, conn, attach_req(original, true))
            .await
            .unwrap_or_else(|_| panic!("switch Attach"));
        let snap: ref_proto::SessionSnapshot = serde_json::from_value(reply["snapshot"].clone())
            .unwrap_or_else(|_| panic!("switch snapshot"));
        let live = hub.session(&original.id).expect("switch attached");
        let base = live.lock().text_base.clone();
        let actual = switch_live(hub, &live, conn, &base, &want.info.agent, false);
        assert!(
            snap.info == live.info()
                && snap.start_seq == 0
                && !snap.more_before
                && snap.queued.is_empty()
                && snap.total_messages == want.messages.len() as u64
                && json!(snap.messages) == json!(want.messages)
                && json!(actual.messages) == json!(want.messages)
                && actual.info == want.info,
            "switch snapshot state"
        );
        let rows = switch_disk(hub, &live.id);
        assert!(
            matches_rows(&rows, want) && matches_rows(&rows, &actual) && !base.conflicted(),
            "switch attached rows"
        );
        assert!(
            matches!(switch_events(conn, &live.id).as_slice(),
            [SessionEvent::Info { info }] if info == &snap.info),
            "switch Attach events"
        );
        live
    }

    pub(crate) async fn switch_fixture(text_only: bool) -> (FixtureHub, Arc<Session>, Arc<Conn>) {
        use ref_proto::{Part, Role};
        let (hub, s) = fixture_with(text_only, Arc::new(switch_config)).await;
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: true,
        };
        hub.owner.verify().expect("switch identity");
        assert!(
            hub.store.reference_lease() == Ok(!text_only),
            "switch lease"
        );
        if !text_only {
            drop(
                hub.store
                    .attachments()
                    .unwrap_or_else(|_| panic!("switch depot")),
            );
        }
        assert!(
            switch_disk(&hub, &s.id).is_empty(),
            "switch unpersisted seed"
        );
        // White-box history, not a model request. Keep fixture_with's original Human.
        let (base, seed) = {
            let mut st = s.lock();
            assert!(
                st.messages.len() == 1
                    && st.queue.is_empty()
                    && !update_held(&hub, &s, &st)
                    && st.info.agent == "build"
                    && st.info.attached == 0
                    && st.agent_switch.is_none()
                    && !st.text_base.conflicted()
                    && st.cfg.as_ref() == &switch_config(&hub.owner.path)
                    && hub.owner.path.to_str() == Some(st.info.cwd.as_str()),
                "switch seed state"
            );
            let mut answer =
                crate::session::new_message(Role::Assistant, MessageSource::Human, vec![]);
            answer.agent = Some("build".into());
            answer.model = Some(st.info.model.clone());
            answer.time_end = Some(answer.time);
            answer.parts.push(Part::Text {
                text: "ok".into(),
                time: answer.time,
            });
            st.messages.push(answer);
            (
                st.text_base.clone(),
                freeze_finished(&st, &s.id).expect("switch answered seed"),
            )
        };
        persist(&hub, &s);
        let rows = switch_disk(&hub, &s.id);
        assert!(
            matches_rows(&rows, &seed) && !base.conflicted(),
            "switch seed commit"
        );
        let conn = hub.add_conn();
        {
            let mut c = conn.lock();
            c.hello = true;
            c.cwd = seed.info.cwd.clone();
        }
        let attached = switch_attach(&hub, &conn, &s, &seed).await;
        assert!(
            Arc::ptr_eq(&attached, &s) && Arc::ptr_eq(&s.lock().text_base, &base),
            "switch seed generation"
        );
        retain.pending = false;
        drop(retain);
        (hub, s, conn)
    }

    fn check_switch_note(previous: &Frozen, next: &Frozen, first: bool) {
        use ref_proto::{Part, Role};
        use serde_json::json;
        let [_, _, r] = next.messages.as_slice() else {
            panic!("switch length")
        };
        let to = &next.info.agent;
        let text = format!(
            "[Reminder] The user switched the agent from build to {to}. Your instructions and available tools now \
             come from the {to} agent; where earlier messages conflict with them, follow the {to} agent."
        );
        assert!(
            json!(previous.messages[..2]) == json!(next.messages[..2])
                && r.role == Role::User
                && r.source == MessageSource::Reminder
                && r.time_end.is_none()
                && r.agent.is_none()
                && r.model.is_none()
                && r.error.is_none()
                && r.usage.is_none()
                && r.goal_context.is_none()
                && matches!(r.parts.as_slice(), [Part::Text { text: body, time }]
                if body == &text && (!first || *time == r.time)),
            "switch reminder"
        );
        if !first {
            let old = &previous.messages[2];
            assert!(r.id == old.id && r.time == old.time, "switch identity");
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum SwitchResult {
        Reopened,
        PersistedBConflict,
        Invalid,
    }

    async fn switch_case(text_only: bool, rewrite: bool) -> SwitchResult {
        use serde_json::json;
        let (hub, s, conn) = switch_fixture(text_only).await;
        // No driver task: drive handle directly. Retain on loss of the product
        // watcher(s), Close receipt or Attach worker, including during unwind.
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: true,
        };
        // The original watcher was spawned by create_session. It looks up this
        // probe on notification, not at spawn. Do not add a second watcher.
        let probe = Probe::install(&hub, None);
        let gate = |point| arm(&hub.store.path, &s.id, point);
        let exit = gate(FP::WatchExit);
        let watches = || [Point::WatchReady, Point::WatchDone].map(|p| probe.count(p));
        let base = s.lock().text_base.clone();
        let mut notice = base.wait_conflict();
        let mut draft = switch_live(&hub, &s, &conn, &base, "build", false);
        let mut rows = switch_disk(&hub, &s.id);
        assert!(
            draft.messages.len() == 2
                && matches_rows(&rows, &draft)
                && !base.conflicted()
                && futures_util::poll!(&mut notice).is_pending(),
            "switch A"
        );
        let queued = gate(FP::CheckedQueued);
        let checked = gate(FP::CheckedStart);
        let answered = gate(FP::Answered);
        let receipts = || [queued.count(), checked.count(), answered.count()];
        let mut rejected = false;
        for agent in ["worker", "review"] {
            let first = agent == "worker";
            if !first && !rewrite {
                break;
            }
            let saves = [FP::LiveStart, FP::Staged, FP::Committed, FP::AfterCleanup].map(gate);
            let req = Request::SetAgent {
                session_id: s.id.clone(),
                agent: agent.into(),
            };
            let reply = crate::api::handle(&hub, &conn, req)
                .await
                .unwrap_or_else(|_| panic!("switch {} entry", if first { "B" } else { "C" }));
            let next = switch_live(&hub, &s, &conn, &base, agent, true);
            let info = s.info();
            assert!(reply["session"] == json!(info), "switch reply");
            check_switch_note(&draft, &next, first);

            // SetAgent must deliver the full Message/Info prefix before the disk barrier.
            let mut events = switch_events(&conn, &s.id);
            let [SessionEvent::Message { message }, rest @ ..] = events.as_slice() else {
                panic!("switch event order");
            };
            let n = if first { 2 } else { 1 };
            assert!(
                json!(message) == json!(next.messages[2])
                    && rest.len() >= n
                    && rest[..n]
                        .iter()
                        .all(|e| matches!(e, SessionEvent::Info { info: i } if i == &info)),
                "switch delivery"
            );

            // Freeze facts before check_text_save: a failed check can itself
            // set the conflict bit and wake both receivers.
            let disk = switch_disk(&hub, &s.id);
            let counts = saves.each_ref().map(Gate::count);
            let conflict = base.conflicted();
            assert!(receipts() == [0; 3], "unexpected checked save");
            if conflict {
                assert!(
                    !first && disk == rows && counts == [1, 0, 0, 1],
                    "switch rejected preimage"
                );
                assert!(
                    matches!(
                        tokio::time::timeout(SESSION_STOP_WAIT, &mut notice).await,
                        Ok(true)
                    ),
                    "switch conflict notice"
                );
                probe.reached(Point::WatchReady, 1).await;
                probe.reached(Point::WatchDone, 1).await;
                exit.wait().await;
                assert!(
                    watches() == [1, 1] && exit.count() == 1,
                    "switch conflict watcher"
                );
            } else {
                assert!(counts == [1; 4], "switch live save counts: {counts:?}");
                assert!(
                    matches_rows(&disk, &next)
                        && disk[1..3] == rows[1..3]
                        && (first || disk[3][..3] == rows[3][..3]),
                    "switch missing or partial commit"
                );
                assert!(
                    futures_util::poll!(&mut notice).is_pending()
                        && watches() == [0, 0]
                        && exit.count() == 0,
                    "switch premature notice"
                );
            }
            // The watcher Error may already be in the first drain. Check the combined tail once.
            events.extend(switch_events(&conn, &s.id));
            let tail = &events[1 + n..];
            assert!(
                if conflict {
                    matches!(tail, [SessionEvent::Error { text }] if text == SAVE_CONFLICT)
                } else {
                    tail.is_empty()
                },
                "switch delivery tail"
            );
            assert!(
                hub.store.check_text_save(base.clone()).is_err() == conflict
                    && base.conflicted() == conflict,
                "switch postcheck"
            );
            rejected = conflict;
            draft = next;
            rows = disk;
        }

        let expected = if rewrite { "review" } else { "worker" };
        assert!(
            draft.info.agent == expected && draft.messages.len() == 3,
            "switch final draft"
        );
        let close = Request::Close {
            session_id: s.id.clone(),
        };
        let result = if rejected {
            let edit = Request::SetAgent {
                session_id: s.id.clone(),
                agent: "audit".into(),
            };
            let undo = Request::Undo {
                session_id: s.id.clone(),
                message_id: Some(draft.messages[2].id.clone()),
            };
            let live = gate(FP::LiveStart);
            for req in [edit, undo, close] {
                let reply = crate::api::handle(&hub, &conn, req).await;
                assert!(
                    reply.is_err_and(|e| e.message == SAVE_CONFLICT && e.code.is_none()),
                    "switch refusal"
                );
                let kept = switch_live(&hub, &s, &conn, &base, "review", true);
                assert!(
                    base.conflicted()
                        && kept.info == draft.info
                        && json!(kept.messages) == json!(draft.messages),
                    "switch lost draft"
                );
            }
            assert!(
                switch_disk(&hub, &s.id) == rows
                    && receipts() == [0; 3]
                    && live.count() == 0
                    && switch_events(&conn, &s.id).is_empty(),
                "switch rejected save or events"
            );
            SwitchResult::PersistedBConflict
        } else {
            // Both the unmodified B control and the successful C rewrite must
            // survive a real checked Close, then Attach on the same connection.
            let d = Instant::now() + SESSION_STOP_WAIT / 2;
            let reply = crate::api::handle(&hub, &conn, close).await;
            assert!(
                Instant::now() < d
                    && reply.is_ok()
                    && answered.seen_before(1, d).await
                    && final_probe::fence(&hub.store, &s.id, d) == Ok(true)
                    && receipts() == [1; 3],
                "switch checked close"
            );
            let mut closed = draft.clone();
            {
                let st = s.lock();
                assert!(
                    st.closed && st.info.closed_at.is_some() && Arc::ptr_eq(&base, &st.text_base),
                    "switch closed generation"
                );
                closed.info.closed_at = st.info.closed_at;
            }
            let saved = switch_disk(&hub, &s.id);
            assert!(
                hub.session(&s.id).is_none()
                    && !conn.lock().subscribed_to(&s.id)
                    && matches_rows(&saved, &closed)
                    && saved[1..] == rows[1..]
                    && matches!(
                        switch_events(&conn, &s.id).as_slice(),
                        [SessionEvent::Closed]
                    ),
                "switch close state"
            );
            let new = switch_attach(&hub, &conn, &s, &draft).await;
            let fresh = new.lock().text_base.clone();
            assert!(
                !Arc::ptr_eq(&s, &new)
                    && !Arc::ptr_eq(&base, &fresh)
                    && !base.conflicted()
                    && !fresh.conflicted()
                    && hub.store.check_text_save(fresh.clone()).is_ok()
                    && probe.count(Point::WatchEnter) == 1
                    && probe.count(Point::WorkerDone) == 2
                    && watches() == [0, 0]
                    && exit.count() == 0
                    && futures_util::poll!(&mut notice).is_pending(),
                "switch reopened generation"
            );
            SwitchResult::Reopened
        };

        // Keep the original generation alive. On success both silent watchers
        // must actually exit; cancellation alone proves neither exit nor delivery.
        hub.remove_conn(conn.id);
        let d = hub.owner.clock.deadline();
        hub.shutdown.cancel();
        let exits = if rejected { 1 } else { 2 };
        assert!(
            exit.seen_before(exits, d).await
                && watches() == [usize::from(rejected); 2]
                && !probe.expired.load(SeqCst),
            "switch watcher retirement"
        );
        retain.pending = false;
        result
    }

    #[tokio::test]
    async fn switched_history_in_both_modes() {
        use SwitchResult::*;
        use futures_util::FutureExt;
        let mut results = Vec::new();
        for text_only in [false, true] {
            for rewrite in [false, true] {
                // Include FixtureHub retirement in each independent outcome.
                let case = std::panic::AssertUnwindSafe(switch_case(text_only, rewrite));
                results.push(case.catch_unwind().await.unwrap_or(Invalid));
            }
        }
        assert_eq!(
            results,
            [Reopened, Reopened, Reopened, Reopened],
            "Shared B/BC, TextOnly B/BC"
        );
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SwitchCut {
        Batch,
        Staged,
        Close,
        Held,
        Cancel,
        Timeout,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum OrderResult {
        Verified,
        BindingRejected,
        Invalid,
    }

    // Both event prefixes must be complete before the DB can commit B or C.
    async fn ordered_switch(
        hub: &FixtureHub,
        s: &Arc<Session>,
        conn: &Arc<Conn>,
        base: &Arc<TextBase>,
        previous: &Frozen,
        agent: &str,
    ) -> Frozen {
        use serde_json::json;
        let req = Request::SetAgent {
            session_id: s.id.clone(),
            agent: agent.into(),
        };
        let reply = crate::api::handle(hub, conn, req)
            .await
            .unwrap_or_else(|_| panic!("ordered switch entry"));
        let next = switch_live(hub, s, conn, base, agent, true);
        let first = agent == "worker";
        check_switch_note(previous, &next, first);
        let info = s.info();
        let events = switch_events(conn, &s.id);
        assert!(
            !base.conflicted()
                && reply["session"] == json!(info)
                && matches!(events.as_slice(), [SessionEvent::Message { message }, rest @ ..]
                if json!(message) == json!(next.messages[2]) && rest.len() == 1 + usize::from(first)
                    && rest.iter().all(|e| matches!(e, SessionEvent::Info { info: i } if i == &info))),
            "ordered switch delivery"
        );
        next
    }

    async fn switch_order_case(
        clock: Arc<CleanupClock>,
        text_only: bool,
        cut: SwitchCut,
    ) -> OrderResult {
        use SwitchCut::*;
        use serde_json::json;
        let (mut hub, s, conn) = switch_fixture(text_only).await;
        hub.owner.clock = clock;
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: true,
        };
        let probe = Probe::install(&hub, None);
        let path = &hub.store.path;
        let gate = |point| arm(path, &s.id, point);
        let exit = gate(FP::WatchExit);
        let base = s.lock().text_base.clone();
        let mut notice = base.wait_conflict();
        let a = switch_live(&hub, &s, &conn, &base, "build", false);
        let seed = switch_disk(&hub, &s.id);
        assert!(
            a.messages.len() == 2
                && matches_rows(&seed, &a)
                && !base.conflicted()
                && futures_util::poll!(&mut notice).is_pending(),
            "ordered seed"
        );

        let queued = gate(FP::CheckedQueued);
        let checked = gate(FP::CheckedStart);
        let check = gate(FP::BeforeCheck);
        let answer = if matches!(cut, Held | Cancel | Timeout) {
            pause(path, &s.id, FP::BeforeAnswer)
        } else {
            gate(FP::BeforeAnswer)
        };
        let answered = gate(FP::Answered);
        let receipts = || {
            [
                queued.count(),
                checked.count(),
                check.count(),
                answer.count(),
                answered.count(),
            ]
        };
        let skipped = gate(FP::LiveSkipped);
        let binding = gate(FP::BindingRejected);
        let live = gate(FP::LiveStart);
        let (c, rows, rejected) = {
            let staged = if cut == Staged {
                pause(path, &s.id, FP::Staged)
            } else {
                gate(FP::Staged)
            };
            let first = (cut != Staged).then(|| pause(path, "", FP::FirstReceived));
            let stop = first.as_ref().unwrap_or(&staged);
            let committed = pause(path, &s.id, FP::Committed);
            let cleaned = gate(FP::AfterCleanup);
            let counts = || {
                [
                    skipped.count(),
                    live.count(),
                    staged.count(),
                    committed.count(),
                    cleaned.count(),
                    binding.count(),
                ]
            };
            let b = ordered_switch(&hub, &s, &conn, &base, &a, "worker").await;
            let n = usize::from(cut == Staged);
            assert!(
                stop.reached(SESSION_STOP_WAIT / 2)
                    && stop.count() == 1
                    && counts() == [0, n, n, 0, 0, 0],
                "ordered B cut"
            );
            let c = ordered_switch(&hub, &s, &conn, &base, &b, "review").await;
            assert!(
                switch_read(&hub, &s.id) == seed
                    && stop.reached(Duration::ZERO)
                    && stop.count() == 1
                    && counts() == [0, n, n, 0, 0, 0]
                    && receipts() == [0; 5],
                "ordered C before release"
            );
            stop.release();

            // The first COMMIT is visible to a fresh reader, but the DB thread
            // cannot publish it or start a subsequent command until released.
            assert!(
                committed.reached(SESSION_STOP_WAIT / 2) && stop.reached(Duration::ZERO),
                "first COMMIT"
            );
            let initial = switch_read(&hub, &s.id);
            let skip = skipped.count();
            assert!(
                skip <= 1
                    && counts() == [skip, 1, 1, 1, 0, 0]
                    && !base.conflicted()
                    && matches_rows(&initial, if skip == 1 { &c } else { &b })
                    && initial[1..3] == seed[1..]
                    && live.at() <= staged.at()
                    && staged.at() <= committed.at(),
                "ordered first disk"
            );
            if skip == 1 {
                assert!(
                    cut != Staged && skipped.at() <= live.at(),
                    "ordered skipped B"
                );
            }
            if let Some(first) = &first {
                assert!(first.count() == 1, "ordered batch drain");
            }
            drop(first); // do not count the later FIFO barrier as another batch
            committed.release();
            let rows = switch_disk(&hub, &s.id);
            let rejected = base.conflicted();
            assert!(
                committed.reached(Duration::ZERO)
                    && staged.reached(Duration::ZERO)
                    && receipts() == [0; 5],
                "ordered save boundary"
            );
            if rejected {
                // B is known committed. Only r changed among the retained rows;
                // C ran once and failed *inside* the binding comparison.
                assert!(
                    cut == Staged
                        && counts() == [0, 2, 1, 1, 2, 1]
                        && rows == initial
                        && committed.at() <= cleaned.at()
                        && cleaned.at() <= binding.at(),
                    "ordered rejected C"
                );
            } else {
                // Only same-batch B is skipped. Each executed SaveLive starts once,
                // including C when B was already staged.
                let skipped = usize::from(cut != Staged);
                let writes = 2 - skipped;
                assert!(
                    counts() == [skipped, writes, writes, writes, writes, 0]
                        && matches_rows(&rows, &c)
                        && rows[1..3] == seed[1..]
                        && rows[3][..3] == initial[3][..3]
                        && (skip == 0 || rows == initial),
                    "ordered committed C"
                );
            }
            (c, rows, rejected)
        };
        let kept = || {
            let draft = switch_live(&hub, &s, &conn, &base, "review", true);
            assert!(
                matches!(hub.loadable_session(&s.id), Ok(Some(now)) if Arc::ptr_eq(&s, &now))
                    && draft.info == c.info
                    && json!(draft.messages) == json!(c.messages)
                    && draft.reported == c.reported
                    && draft.context_notice == c.context_notice,
                "ordered lost C"
            );
        };
        kept();
        let close = || Request::Close {
            session_id: s.id.clone(),
        };
        let mut exits = 1;
        if rejected {
            exit.wait().await;
            assert!(
                matches!(switch_events(&conn, &s.id).as_slice(),
                [SessionEvent::Error { text }] if text == SAVE_CONFLICT),
                "ordered C notice"
            );
            let refused = crate::api::handle(&hub, &conn, close()).await;
            assert!(
                refused.is_err_and(|e| e.message == SAVE_CONFLICT && e.code.is_none())
                    && switch_disk(&hub, &s.id) == rows
                    && receipts() == [0; 5]
                    && binding.count() == 1
                    && live.count() == 2
                    && skipped.count() == 0,
                "ordered rejected Close"
            );
            kept();
        } else {
            assert!(
                exit.count() == 0
                    && futures_util::poll!(&mut notice).is_pending()
                    && switch_events(&conn, &s.id).is_empty()
                    && hub.store.check_text_save(base.clone()).is_ok()
                    && !base.conflicted(),
                "ordered pre-Close C"
            );
        }

        if matches!(cut, Close | Held | Cancel | Timeout) {
            let late = matches!(cut, Cancel | Timeout);
            let prior = skipped.count();
            let staged = gate(FP::Staged);
            let committed = gate(FP::Committed);
            let cleaned = gate(FP::AfterCleanup);
            let saved = || {
                staged.count() == 1
                    && committed.count() == 1
                    && cleaned.count() == 1
                    && binding.count() == 0
                    && skipped.count() == prior
                    && live.count() == 1
            };
            let mut closed = c.clone();
            let mut before = None;
            let (h, client, req) = (Arc::clone(&hub), conn.clone(), close());
            let mark = hub.task();
            let t0 = Instant::now();
            let short = SESSION_STOP_WAIT / 2;
            let early = t0 + short;
            let mut work = tokio::spawn(async move {
                let result = crate::api::handle(&h, &client, req).await;
                (Instant::now(), result)
            });
            let mut d = early;
            if cut != Close {
                assert!(
                    answer.seen_before(1, early).await
                        && queued.seen_before(1, early).await
                        && receipts() == [1, 1, 1, 1, 0]
                        && hub.loadable_session(&s.id).is_err()
                        && saved()
                        && !base.conflicted()
                        && !work.is_finished(),
                    "ordered pending receipt"
                );
                {
                    let st = s.lock();
                    assert!(
                        registered(&hub, &s)
                            && st.closed
                            && st.info.closed_at.is_some()
                            && st.info.attached == 1
                            && Arc::ptr_eq(&st.text_base, &base)
                            && memory_matches(&st, &c, false),
                        "ordered temporary close"
                    );
                    closed.info.closed_at = st.info.closed_at;
                }
                let raw = switch_read(&hub, &s.id);
                assert!(
                    matches_rows(&raw, &closed)
                        && raw[1..] == rows[1..]
                        && conn.lock().fg.contains(&s.id)
                        && switch_events(&conn, &s.id).is_empty()
                        && !work.is_finished()
                        && Instant::now() < early,
                    "ordered early unload"
                );
                before = Some(raw);
                if late {
                    // Wait for a draft failure, not a reply from the parked DB.
                    // The timeout case uses Close's own deadline, never abort().
                    if cut == Cancel {
                        work.abort();
                    }
                    let limit = if cut == Timeout {
                        early + SESSION_STOP_WAIT
                    } else {
                        early
                    };
                    assert!(exit.seen_before(1, limit).await, "ordered draft failure");
                    while !work.is_finished() && Instant::now() < limit {
                        tokio::task::yield_now().await;
                    }
                    assert!(
                        work.is_finished()
                            && base.conflicted()
                            && Instant::now() < limit
                            && matches!(switch_events(&conn, &s.id).as_slice(),
                            [SessionEvent::Error { text }] if text == SAVE_CONFLICT),
                        "ordered draft restore"
                    );
                    kept();
                    if cut == Timeout {
                        d = Instant::now() + short;
                    }
                }
                assert!(
                    answer.reached(Duration::ZERO) && answered.count() == 0,
                    "ordered premature answer"
                );
                answer.release();
            }
            let joined = reap_before(&mut work, mark, d)
                .await
                .expect("ordered Close driver");
            let ret = match (cut, joined) {
                (Cancel, Err(e)) if e.is_cancelled() => None,
                (Timeout, Ok((at, Err(e))))
                    if e.message == SAVE_CONFLICT
                        && e.code.is_none()
                        && at >= t0 + SESSION_STOP_WAIT =>
                {
                    Some(at)
                }
                (Close | Held, Ok((at, Ok(v)))) if v == json!({}) => Some(at),
                _ => panic!("ordered Close outcome"),
            };
            assert!(
                answered.seen_before(1, d).await
                    && final_probe::fence(&hub.store, &s.id, d) == Ok(true)
                    && receipts() == [1; 5]
                    && saved()
                    && answer.reached(Duration::ZERO),
                "ordered Close receipt"
            );
            // CheckedQueued is after send, Answered after the reply attempt.
            // Neither is ordered against the other thread's next instruction.
            let sent = queued.at();
            let start = checked.at();
            let end = answered.at();
            assert!(
                t0 <= sent
                    && sent < early
                    && t0 <= start
                    && start <= staged.at()
                    && staged.at() <= committed.at()
                    && committed.at() <= check.at()
                    && check.at() <= cleaned.at()
                    && cleaned.at() <= answer.at()
                    && answer.at() < early
                    && answer.at() <= end
                    && end < d
                    && ret.is_none_or(|at| sent <= at
                        && answer.at() <= at
                        && at < d
                        && (!late || at <= end)),
                "ordered Close interval"
            );
            if late {
                // Dropping the Close waiter can detach its blocking receipt job.
                // A joined sentinel behind it in this private single-slot pool
                // and release of SaveWait's base are separate from Answered.
                let mark = hub.task();
                let mut sentinel = tokio::task::spawn_blocking(|| ());
                assert!(
                    matches!(reap_before(&mut sentinel, mark, d).await, Some(Ok(())))
                        && Arc::strong_count(&base) == 2,
                    "ordered receipt retirement"
                );
                kept();
                assert!(
                    base.conflicted() && exit.count() == 1,
                    "ordered late answer cleared failure"
                );
            } else {
                assert!(
                    hub.session(&s.id).is_none()
                        && !conn.lock().subscribed_to(&s.id)
                        && !base.conflicted()
                        && matches!(
                            switch_events(&conn, &s.id).as_slice(),
                            [SessionEvent::Closed]
                        ),
                    "ordered confirmed Close"
                );
                let st = s.lock();
                assert!(
                    st.closed && Arc::ptr_eq(&st.text_base, &base) && st.info.closed_at.is_some(),
                    "ordered retired generation"
                );
                closed.info.closed_at = st.info.closed_at;
            }
            let after = switch_read(&hub, &s.id);
            assert!(
                matches_rows(&after, &closed)
                    && after[1..] == rows[1..]
                    && before.is_none_or(|raw| raw == after),
                "ordered Close disk"
            );
            if !late {
                let new = switch_attach(&hub, &conn, &s, &c).await;
                let fresh = new.lock().text_base.clone();
                assert!(
                    !Arc::ptr_eq(&new, &s)
                        && !Arc::ptr_eq(&fresh, &base)
                        && !fresh.conflicted()
                        && !base.conflicted()
                        && probe.count(Point::WorkerDone) == 2,
                    "ordered reopened C"
                );
                exits = 2;
            }
        }

        let conflict = rejected || matches!(cut, Cancel | Timeout);
        if conflict {
            assert!(
                matches!(
                    tokio::time::timeout(SESSION_STOP_WAIT, &mut notice).await,
                    Ok(true)
                ) && base.conflicted()
                    && exit.count() == 1,
                "ordered conflict"
            );
        } else {
            assert!(
                exit.count() == 0
                    && !base.conflicted()
                    && futures_util::poll!(&mut notice).is_pending(),
                "ordered premature watcher exit"
            );
        }
        assert!(switch_events(&conn, &s.id).is_empty(), "ordered event tail");
        hub.remove_conn(conn.id);
        let d = hub.owner.clock.deadline();
        hub.shutdown.cancel();
        assert!(
            exit.seen_before(exits, d).await
                && probe.count(Point::WatchEnter) == exits - 1
                && probe.count(Point::WatchReady) == usize::from(conflict)
                && probe.count(Point::WatchDone) == usize::from(conflict)
                && !probe.expired.load(SeqCst),
            "ordered watcher retirement"
        );
        retain.pending = false;
        if rejected {
            OrderResult::BindingRejected
        } else {
            OrderResult::Verified
        }
    }

    #[tokio::test]
    async fn switch_batch_and_close_order() {
        use SwitchCut::*;
        let mut failures = Vec::new();
        for text_only in [false, true] {
            for cut in [Batch, Staged, Close, Held, Cancel, Timeout] {
                // Construct and retire each owner inside its own driver. A red
                // staged rewrite must not suppress the independent Close cases.
                let result = tokio::task::spawn_blocking(move || {
                    let mut result = OrderResult::Invalid;
                    let out = &mut result;
                    run_driven(1, |clock| async move {
                        *out = switch_order_case(clock, text_only, cut).await;
                    });
                    result
                })
                .await
                .unwrap_or(OrderResult::Invalid);
                if result != OrderResult::Verified {
                    failures.push((text_only, cut, result));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "switch order (text_only, cut, outcome): {failures:?}"
        );
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DeliveryCut {
        IdleC,
        BusyC,
        BackToA,
    }

    async fn delivery_case(text_only: bool, cut: DeliveryCut) {
        use crate::session::MidLocation;
        use DeliveryCut::*;
        use futures_util::FutureExt;
        use serde_json::json;
        use std::panic::AssertUnwindSafe;
        use tokio::sync::oneshot;

        let (hub, s, conn) = switch_fixture(text_only).await;
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: true,
        };
        let base = s.lock().text_base.clone();
        let mut notice = base.wait_conflict();
        let a = switch_live(&hub, &s, &conn, &base, "build", false);
        let seed = switch_disk(&hub, &s.id);
        assert!(
            a.messages.len() == 2
                && matches_rows(&seed, &a)
                && !base.conflicted()
                && futures_util::poll!(&mut notice).is_pending(),
            "delivery seed"
        );
        let probe = Probe::install(&hub, None);
        let gate = |point| arm(&hub.store.path, &s.id, point);
        let exit = gate(FP::WatchExit);
        let stop = pause(&hub.store.path, &s.id, FP::BeforeFinishPersist);
        let writes = [FP::LiveStart, FP::Staged, FP::Committed, FP::AfterCleanup].map(gate);
        let excluded = [
            FP::LiveSkipped,
            FP::BindingRejected,
            FP::CheckedQueued,
            FP::CheckedStart,
        ]
        .map(gate);
        let saved = |n| {
            writes.each_ref().map(Gate::count) == [n; 4]
                && excluded.iter().all(|g| g.count() == 0)
                && !base.conflicted()
                && exit.count() == 0
        };

        // start_custom_run detaches its task. On a private current-thread runtime
        // the driver cannot poll `left` again until the sending poll (including
        // RunGuard::finish) returns. Check task retirement *before* shutdown.
        let (ready, started) = oneshot::channel();
        let (finish, resume) = oneshot::channel::<()>();
        let (h, x) = (Arc::clone(&hub), s.clone());
        let mark = hub.task();
        let mut driver = tokio::task::spawn_blocking(move || {
            run_driven(1, |_| async move {
                let (leaving, left) = oneshot::channel();
                let metrics = tokio::runtime::Handle::current().metrics();
                assert!(
                    crate::engine::start_custom_run(&h, &x, move |_, session, _| async move {
                        let id = session.lock().run.as_ref().expect("delivery run").id;
                        let _ = ready.send(id);
                        let released = matches!(
                            tokio::time::timeout(SESSION_STOP_WAIT, resume).await,
                            Ok(Ok(()))
                        );
                        let _ = leaving.send(released);
                    })
                    .is_ok()
                        && metrics.num_alive_tasks() == 1,
                    "delivery start"
                );
                assert!(
                    matches!(
                        tokio::time::timeout(SESSION_STOP_WAIT * 2, left).await,
                        Ok(Ok(true))
                    ) && metrics.num_alive_tasks() == 0,
                    "delivery task exit"
                );
            })
        });

        let held = AssertUnwindSafe(async {
            let id = tokio::time::timeout(SESSION_STOP_WAIT, started)
                .await
                .ok()
                .and_then(Result::ok)
                .expect("delivery ready");
            let capture = |agent: &str, busy: bool| {
                let st = s.lock();
                let info = st.info.clone();
                let status = if busy {
                    SessionStatus::Busy
                } else {
                    SessionStatus::Idle
                };
                assert!(
                    registered(&hub, &s)
                        && info.live
                        && info.id == s.id
                        && info.attached == 1
                        && info.agent == agent
                        && st.agent_switch.is_some() == (agent != "build")
                        && st.last_run_id == Some(id)
                        && st.run.as_ref().map(|r| r.id) == busy.then_some(id)
                        && info.busy_since.is_some() == busy
                        && info.status == status
                        && info.last_error.is_none()
                        && !st.closed
                        && info.closed_at.is_none()
                        && info.model == a.info.model
                        && !st.model_explicit,
                    "delivery session"
                );
                assert!(
                    Arc::ptr_eq(&st.text_base, &base)
                        && st.window_start_seq == 0
                        && base.floor() == 0
                        && base.id_floor() == 0
                        && !st.history_barrier
                        && st.dup_anchor.is_none()
                        && st.queue.is_empty()
                        && !update_held(&hub, &s, &st)
                        && st
                            .messages
                            .iter()
                            .enumerate()
                            .all(|(i, m)| st.unique_mid(&m.id) == Some(MidLocation::Message(i))),
                    "delivery positions"
                );
                let mut frozen = a.clone();
                frozen.info = info.clone();
                frozen.info.live = false;
                frozen.info.attached = 0;
                frozen.info.status = SessionStatus::Idle;
                frozen.info.busy_since = None;
                frozen.messages = st.messages.clone();
                assert!(
                    st.reported == a.reported && st.context_notice == a.context_notice,
                    "delivery flags"
                );
                (info, frozen)
            };
            let info_only = |want: &SessionInfo| {
                matches!(switch_events(&conn, &s.id).as_slice(),
                [SessionEvent::Info { info }] if info == want)
            };
            let (start, initial) = capture("build", true);
            assert!(
                info_only(&start) && matches_rows(&seed, &initial) && saved(0),
                "delivery busy"
            );
            let last = match cut {
                IdleC => "worker",
                BusyC => "review",
                BackToA => "build",
            };
            let mut pending = seed.clone();
            let n = if cut == IdleC { 1 } else { 2 };
            for (i, &agent) in ["worker", last][..n].iter().enumerate() {
                let req = Request::SetAgent {
                    session_id: s.id.clone(),
                    agent: agent.into(),
                };
                let reply = crate::api::handle(&hub, &conn, req)
                    .await
                    .unwrap_or_else(|_| panic!("delivery busy switch"));
                let (info, draft) = capture(agent, true);
                assert!(
                    reply["session"] == json!(info)
                        && info_only(&info)
                        && info.busy_since == start.busy_since
                        && json!(draft.messages) == json!(a.messages),
                    "delivery pending only"
                );
                pending = switch_disk(&hub, &s.id);
                assert!(
                    matches_rows(&pending, &draft)
                        && pending[1..] == seed[1..]
                        && saved(i + 1)
                        && stop.count() == 0,
                    "delivery selection commit"
                );
            }

            let entries = probe.count(Point::PersistEnter);
            assert!(
                finish.send(()).is_ok() && stop.reached(SESSION_STOP_WAIT / 2),
                "delivery finish cut"
            );
            let (idle, delivered) = capture(last, false);
            let events = switch_events(&conn, &s.id);
            let tail = if cut == BackToA {
                assert!(
                    json!(delivered.messages) == json!(a.messages),
                    "delivery cancelled pending"
                );
                events.as_slice()
            } else {
                check_switch_note(&a, &delivered, true);
                let mut busy = idle.clone();
                busy.status = SessionStatus::Busy;
                busy.busy_since = start.busy_since;
                let [
                    SessionEvent::Message { message },
                    SessionEvent::Info { info },
                    rest @ ..,
                ] = events.as_slice()
                else {
                    panic!("delivery reminder prefix")
                };
                assert!(
                    json!(message) == json!(delivered.messages[2]) && info == &busy,
                    "delivery new reminder"
                );
                rest
            };
            assert!(
                matches!(tail, [SessionEvent::Info { info: x }, SessionEvent::Info { info: y }]
                if x == &idle && y == &idle),
                "delivery idle events"
            );
            // Only the run is parked, never the Store. Drain even here to rule
            // out an already sent (but not yet executed) save containing r.
            assert!(
                switch_disk(&hub, &s.id) == pending
                    && saved(n)
                    && probe.count(Point::PersistEnter) == entries
                    && stop.count() == 1
                    && stop.reached(Duration::ZERO),
                "delivery before any reminder send"
            );

            let (want, rows) = if cut == IdleC {
                let req = Request::SetAgent {
                    session_id: s.id.clone(),
                    agent: "review".into(),
                };
                let reply = crate::api::handle(&hub, &conn, req)
                    .await
                    .unwrap_or_else(|_| panic!("delivery idle switch"));
                let (info, c) = capture("review", false);
                check_switch_note(&delivered, &c, false);
                assert!(
                    reply["session"] == json!(info)
                        && matches!(switch_events(&conn, &s.id).as_slice(),
                    [SessionEvent::Message { message }, SessionEvent::Info { info: i }]
                        if json!(message) == json!(c.messages[2]) && i == &info),
                    "delivery rewrite events"
                );
                let rows = switch_disk(&hub, &s.id);
                assert!(
                    matches_rows(&rows, &c) && rows[1..3] == seed[1..],
                    "delivery C first on disk"
                );
                (c, rows)
            } else {
                (delivered, pending)
            };
            assert!(
                saved(2) && stop.reached(Duration::ZERO) && !driver.is_finished(),
                "delivery held"
            );
            (id, want, rows, probe.count(Point::PersistEnter))
        })
        .catch_unwind()
        .await;

        // Also unblock and actually collect the driver on a failed handshake.
        stop.release();
        join_driver(&mut driver, mark, &hub.owner.clock, || stop.release()).await;
        let (id, want, before, entries) = held.unwrap_or_else(|e| std::panic::resume_unwind(e));
        let rows = switch_disk(&hub, &s.id);
        assert!(
            stop.count() == 1
                && stop.reached(Duration::ZERO)
                && probe.count(Point::PersistEnter) == entries + 1
                && saved(3)
                && matches_rows(&rows, &want)
                && rows[1..3] == seed[1..]
                && (cut == BusyC || rows == before),
            "delivery relocked save"
        );
        {
            let mut info = want.info.clone();
            info.live = true;
            info.attached = 1;
            let st = s.lock();
            assert!(
                registered(&hub, &s)
                    && Arc::ptr_eq(&st.text_base, &base)
                    && st.last_run_id == Some(id)
                    && st.info == info
                    && !st.closed
                    && st.agent_switch.is_some() == (cut != BackToA)
                    && memory_matches(&st, &want, false),
                "delivery retained draft"
            );
        }
        assert!(conn.lock().fg.contains(&s.id), "delivery foreground");
        assert!(
            switch_events(&conn, &s.id).is_empty()
                && futures_util::poll!(&mut notice).is_pending()
                && hub.store.check_text_save(base.clone()).is_ok()
                && !base.conflicted(),
            "delivery final check"
        );
        hub.remove_conn(conn.id);
        let d = hub.owner.clock.deadline();
        hub.shutdown.cancel();
        assert!(
            exit.seen_before(1, d).await
                && probe.count(Point::WatchEnter) == 0
                && probe.count(Point::WatchReady) == 0
                && probe.count(Point::WatchDone) == 0
                && !probe.expired.load(SeqCst),
            "delivery watcher retirement"
        );
        retain.pending = false;
    }

    #[tokio::test]
    async fn delivered_before_finish_persist() {
        use DeliveryCut::*;
        use futures_util::FutureExt;
        let mut failures = Vec::new();
        for text_only in [false, true] {
            for cut in [IdleC, BusyC, BackToA] {
                let case = std::panic::AssertUnwindSafe(delivery_case(text_only, cut));
                if case.catch_unwind().await.is_err() {
                    failures.push((text_only, cut));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "delivery (text_only, cut): {failures:?}"
        );
    }

    pub(crate) const BUSY: &str = "Session changed or busy. Please retry.";
    pub(crate) type PausedClose = crate::hub::tests::Paused<Result<(), String>>;

    pub(crate) struct ReloadFixture {
        pub hub: Arc<Hub>,
        pub a: Arc<Session>,
        pub peer: Arc<Session>,
        pub conn: Arc<Conn>,
        pub source: Arc<std::sync::Mutex<Config>>,
        pub reads: Arc<AtomicUsize>,
        pub denied: Arc<AtomicUsize>,
        pub probe: Arc<Probe>,
        _owner: OwnedLeaf,
    }

    pub(crate) async fn reload_fixture(batch: bool) -> ReloadFixture {
        reload_at(batch, &SetupCut::default()).await
    }

    async fn reload_at(batch: bool, cut: &SetupCut) -> ReloadFixture {
        use ref_config::{Action, AgentConfig, ModelConfig, PermissionRules, ProviderConfig};
        use serde_json::json;
        let owner = cut.claim(Family::Reload);
        cut.at(SetupPoint::Leaf).await;
        let dir = owner.path.clone();
        let mut d0 = Config {
            default_agent: "build".into(),
            permission: PermissionRules::from_value(&json!({"read":"allow"})).0,
            model: ModelRef::parse("test/first"),
            ..Default::default()
        };
        for name in ["build", "other"] {
            d0.agents.insert(
                name.into(),
                AgentConfig {
                    name: name.into(),
                    ..Default::default()
                },
            );
        }
        let mut provider = ProviderConfig::default();
        for name in ["first", "second"] {
            let mut model = ModelConfig {
                key: name.into(),
                ..Default::default()
            };
            model.variants.insert("extra".into(), Default::default());
            provider.models.insert(name.into(), model);
        }
        d0.providers.insert("test".into(), provider);
        let mut d1 = d0.clone();
        d1.permission =
            PermissionRules::from_value(&json!({"read":{"*":"allow","probe.txt":"deny"}})).0;
        d1.warnings.push("D1".into());
        if batch {
            d1.model = ModelRef::parse("test/second");
            d1.agents.get_mut("build").unwrap().description = "changed".into();
        }
        for (cfg, action) in [(&d0, Action::Allow), (&d1, Action::Deny)] {
            assert_eq!(cfg.permission_for("build", "read", "probe.txt"), action);
            assert!(!cfg.tool_disabled("build", "read"));
        }
        let source = Arc::new(std::sync::Mutex::new(d0));
        let reads = Arc::new(AtomicUsize::new(0));
        let denied = Arc::new(AtomicUsize::new(0));
        let mut opts = crate::HubOptions::new(dir);
        opts.home = None;
        opts.config_loader = {
            let (source, reads, denied) = (source.clone(), reads.clone(), denied.clone());
            Arc::new(move |_| {
                reads.fetch_add(1, SeqCst);
                let cfg = source.lock().unwrap().clone();
                if cfg.permission_for("build", "read", "probe.txt") == Action::Deny {
                    denied.fetch_add(1, SeqCst);
                }
                cfg
            })
        };
        let hub = open_fixture(owner, opts);
        cut.at(SetupPoint::Hub).await;
        new_live(&hub).await;
        cut.at(SetupPoint::FirstReload).await;
        new_live(&hub).await;
        let [peer, a]: [Arc<Session>; 2] = hub.sessions().try_into().ok().expect("two sessions");
        assert!(peer.id < a.id);
        let conn = hub.add_conn();
        let cwd = a.info().cwd;
        {
            let mut c = conn.lock();
            c.hello = true;
            c.watch_all = true;
            c.cwd = cwd;
        }
        assert!(
            crate::api::handle(&hub, &conn, attach_req(&a, true))
                .await
                .is_ok()
        );
        assert!(conn.lock().fg.contains(&a.id));
        assert_eq!(a.info().attached, 1);
        for s in [&peer, &a] {
            let mut st = s.lock();
            assert!(!st.model_explicit && st.info.agent == "build");
            st.system = Some(vec!["cached".into()]);
            if batch {
                st.push_message(user_message(MessageSource::Human, "keep".into(), vec![]));
                assert!(persist_locked(&hub, s, &st, false));
            }
        }
        assert!(hub.store.flush().is_ok());
        if batch {
            assert!(hub.store.exists(&peer.id) && hub.store.exists(&a.id));
        }
        conn.out.drain();
        *source.lock().unwrap() = d1;
        reads.store(0, SeqCst);
        let probe = Probe::install(&hub, None);
        let FixtureHub {
            inner: hub,
            owner: _owner,
        } = hub;
        ReloadFixture {
            hub,
            a,
            peer,
            conn,
            source,
            reads,
            denied,
            probe,
            _owner,
        }
    }

    pub(crate) fn paused_close(hub: &Arc<Hub>, a: &Arc<Session>) -> PausedClose {
        let (h, s) = (hub.clone(), a.clone());
        let close = crate::hub::tests::paused("peer-close-reserved", async move {
            let edit = h.update.session_edit()?;
            close_peer_in_edit(&h, &s, &edit).await
        });
        assert!(registered(hub, a) && !a.lock().closed);
        assert!(hub.loadable_session(&a.id).is_err_and(|e| e == BUSY));
        close
    }

    // Compare only synthetic state. Never dump config, paths, frames or message bodies.
    pub(crate) struct Baseline {
        states: Vec<(Arc<Config>, serde_json::Value)>,
        mcp: [usize; 4],
        saves: usize,
    }

    impl ReloadFixture {
        pub fn baseline(&self) -> Baseline {
            assert!(self.hub.store.flush().is_ok());
            let states = [&self.peer, &self.a].map(|s| {
                let saved = self.hub.store.exists(&s.id).then(|| {
                    self.hub
                        .store
                        .load(&s.id)
                        .unwrap_or_else(|_| panic!("saved"))
                });
                let st = s.lock();
                let state = serde_json::json!([
                    saved,
                    st.info,
                    st.model_explicit,
                    st.system,
                    st.messages,
                    st.queue,
                    st.agent_switch.is_some(),
                    st.title_started,
                    st.fresh_goal_text,
                    st.last_run_id,
                    st.run.as_ref().map(|r| (r.id, r.cancel.is_cancelled())),
                    st.closed,
                    st.user_aborted
                ]);
                (st.cfg.clone(), state)
            });
            Baseline {
                states: states.into(),
                mcp: self.hub.mcp.counts(),
                saves: SAVES.get(),
            }
        }

        pub fn unchanged(&self, before: Baseline) -> bool {
            let after = self.baseline();
            let quiet = !self.conn.out.drain().iter().any(|f| {
                matches!(
                    f,
                    ref_proto::ServerFrame::Event { .. }
                        | ref_proto::ServerFrame::ConfigChanged { .. }
                )
            });
            quiet
                && after.mcp == before.mcp
                && after.saves == before.saves
                && before
                    .states
                    .iter()
                    .zip(after.states)
                    .all(|((cfg, state), (now, current))| {
                        Arc::ptr_eq(cfg, &now) && *state == current
                    })
        }

        // Poll the actual request once. Keep it pinned while Close obtains its intent.
        pub async fn reserve_during_read<F: Future + Unpin>(&self, work: &mut F) -> PausedClose {
            let guard = self.hub.config_files_lock.lock().await;
            assert!(futures_util::poll!(work).is_pending());
            assert_eq!(self.probe.count(Point::ConfigWait), 1);
            let close = paused_close(&self.hub, &self.a);
            assert_eq!(self.reads.load(SeqCst), 0);
            drop(guard);
            close
        }

        pub fn check_return(&self) {
            assert_eq!(self.reads.load(SeqCst), 1);
            assert_eq!(self.denied.load(SeqCst), 1);
            assert!(crate::api::editable(&self.hub, &self.a, &self.a.lock()).is_ok());
        }
    }

    #[tokio::test]
    async fn peer_close_resolves_attached_tail() {
        let f = reload_fixture(false).await;
        let before = f.baseline();
        let out = crate::peers::run(
            &f.hub,
            &f.peer,
            crate::peers::CLOSE_SESSION,
            &serde_json::json!({"session":f.a.id}),
        )
        .await;
        assert!(out.is_error && out.text.contains("foreground session"));
        assert!(f.unchanged(before));
        assert!(crate::api::editable(&f.hub, &f.a, &f.a.lock()).is_ok());
    }

    #[tokio::test]
    async fn reload_all_rejects_busy_tail() {
        let f = reload_fixture(true).await;
        let before = f.baseline();
        let mut work = Box::pin(reload_all(&f.hub, None));
        let close = f.reserve_during_read(&mut work).await;
        let result = work.await;
        let refused = close.finish();
        let unchanged = f.unchanged(before);
        assert!(refused.is_err_and(|e| e.contains("foreground session")));
        f.check_return();
        assert!(result.is_err_and(|e| e == BUSY) && unchanged);
    }

    #[tokio::test]
    async fn reload_busy_after_plan() {
        let f = reload_fixture(true).await;
        let before = f.baseline();
        let h = f.hub.clone();
        let work =
            crate::hub::tests::paused("reload-planned", async move { reload_all(&h, None).await });
        let close = paused_close(&f.hub, &f.a);
        let result = work.finish();
        let refused = close.finish();
        let unchanged = f.unchanged(before);
        assert!(refused.is_err_and(|e| e.contains("foreground session")));
        f.check_return();
        assert!(result.is_err_and(|e| e == BUSY) && unchanged);
    }

    #[tokio::test]
    async fn reload_late_busy_reports_partial() {
        use ref_proto::ServerFrame;

        let f = reload_fixture(true).await;
        let mcp = f.hub.mcp.counts();
        let h = f.hub.clone();
        let work =
            crate::hub::tests::paused("reload-saved", async move { reload_all(&h, None).await });
        let close = paused_close(&f.hub, &f.a);
        let result = work.finish();
        let refused = close.finish();
        assert!(refused.is_err_and(|e| e.contains("foreground session")));
        f.check_return();
        assert!(result.is_err_and(|e| e.contains("部分生效，请重试") && e.contains(BUSY)));

        let check_models = |tail: &str| {
            assert!(f.hub.store.flush().is_ok());
            for (s, model) in [(&f.peer, "second"), (&f.a, tail)] {
                assert_eq!(s.info().model.model, model);
                let saved = f.hub.store.load(&s.id).unwrap_or_else(|_| panic!("saved"));
                assert_eq!(saved.info.model.model, model);
            }
        };
        let broadcasts = || {
            f.conn
                .out
                .drain()
                .into_iter()
                .filter(|frame| matches!(frame, ServerFrame::ConfigChanged { .. }))
                .count()
        };
        check_models("first");
        assert_eq!(f.hub.mcp.counts(), mcp);
        assert_eq!(broadcasts(), 0);

        let warnings = reload_all(&f.hub, None).await.expect("retry");
        assert_eq!(warnings, ["D1"]);
        check_models("second");
        let [lookups, starts, reads, reconciles] = mcp;
        assert_eq!(
            f.hub.mcp.counts(),
            [lookups + 1, starts + 1, reads, reconciles + 1]
        );
        assert_eq!(broadcasts(), 1);
    }

    pub(crate) async fn close_history(hub: &Arc<Hub>, s: &Arc<Session>) {
        let c = hub.add_conn();
        c.lock().hello = true;
        c.lock().watch.insert(s.id.clone());
        let req = Request::Close {
            session_id: s.id.clone(),
        };
        assert!(crate::api::handle(hub, &c, req).await.is_ok());
        assert!(!registered(hub, s) && !c.lock().watch.contains(&s.id));
        assert_eq!(
            c.out
                .drain()
                .iter()
                .filter(|f| matches!(f, ref_proto::ServerFrame::Event {
            session_id, event: SessionEvent::Closed } if session_id == &s.id))
                .count(),
            1
        );
        hub.remove_conn(c.id);
        let saved = hub
            .store
            .load(&s.id)
            .unwrap_or_else(|_| panic!("closed history"));
        let st = s.lock();
        assert!(st.info.closed_at.is_some() && saved.info.closed_at == st.info.closed_at);
        assert!(
            !saved.messages.is_empty()
                && saved
                    .messages
                    .iter()
                    .map(|m| &m.id)
                    .eq(st.messages.iter().map(|m| &m.id))
        );
    }

    pub(crate) async fn barrier_fixture(
        empty: bool,
        text_only: bool,
    ) -> (FixtureHub, Arc<Session>, rusqlite::Connection) {
        barrier_at(empty, text_only, &SetupCut::default()).await
    }

    async fn barrier_at(
        empty: bool,
        text_only: bool,
        cut: &SetupCut,
    ) -> (FixtureHub, Arc<Session>, rusqlite::Connection) {
        let (hub, old) = fixture_at(text_only, cut).await;
        if !empty {
            old.lock()
                .messages
                .push(user_message(MessageSource::Human, "suffix".into(), vec![]));
        }
        close_history(&hub, &old).await;
        cut.at(SetupPoint::Closed).await;
        assert!(
            hub.store
                .reference_lease()
                .is_ok_and(|shared| shared != text_only)
        );
        let mut pending = PendingDb {
            hub: &hub,
            db: Some(hub.connect()),
        };
        cut.at(SetupPoint::Connected).await;
        let db = pending.db.as_ref().expect("fixture connection");
        assert!(matches!(
            db.execute(
                "UPDATE messages SET data='{' WHERE session_id=? AND seq=0",
                [&old.id]
            ),
            Ok(1)
        ));
        let s = get_or_load(&hub, &old.id)
            .await
            .unwrap_or_else(|_| panic!("reopen"));
        assert!(hub.store.flush().is_ok());
        {
            let st = s.lock();
            assert!(st.history_barrier && st.dup_anchor.is_some() && st.window_start_seq == 1);
            assert!(st.messages.is_empty() == empty && !st.text_base.conflicted());
        }
        let db = pending.db.take().expect("fixture connection");
        drop(pending);
        (hub, s, db)
    }

    pub(crate) async fn new_live(hub: &Arc<Hub>) -> Arc<Session> {
        create_session(
            hub,
            CreateOpts {
                cwd: hub.opts.data_dir.to_str().expect("fixture cwd").into(),
                agent: None,
                model: None,
                name: None,
                unique_suffix: true,
                parent: None,
                must_report: false,
                goal: None,
            },
        )
        .await
        .unwrap_or_else(|_| panic!("create"))
    }

    pub(crate) async fn history() -> (FixtureHub, Arc<Session>, Arc<Session>) {
        let (hub, s) = fixture(false).await;
        close_history(&hub, &s).await;
        let y = new_live(&hub).await;
        (hub, s, y)
    }

    async fn worker_cut(cancel: bool) {
        let (hub, x, _) = history().await;
        let starts = hub.mcp.counts()[1];
        let c = hub.add_conn();
        let p = Probe::install(&hub, Some(Point::ConfigWork));
        let release = Release(p.clone());
        assert_eq!(load_state(&hub, &x, &c).await, (true, None, 1, 4));
        let mut work = Box::pin(crate::api::attach_socket(&hub, &c, 1, attach_req(&x, true)));
        p.drive(&mut work, Point::ConfigWork, 1).await;
        let during = load_state(&hub, &x, &c).await;
        let held_before = hub.config_files_lock.try_lock().is_err();
        let mut pending = None;
        let settled = if cancel {
            c.kill.cancel();
            match futures_util::poll!(&mut work) {
                std::task::Poll::Ready(r) => r.is_err_and(|e| e.message == "Connection closed."),
                std::task::Poll::Pending => {
                    pending = Some(work);
                    false
                }
            }
        } else {
            drop(work);
            true
        };
        let after = load_state(&hub, &x, &c).await;
        let held = hub.config_files_lock.try_lock().is_err();
        let cwd = x.info().cwd;
        let mut next = std::pin::pin!(load_config(&hub, &cwd));
        let status = futures_util::poll!(&mut next);
        let waiting = (
            status.is_pending(),
            p.count(Point::ConfigWait),
            p.count(Point::ConfigWork),
        );
        drop(release);
        if let Some(work) = pending {
            assert!(
                tokio::time::timeout(SESSION_STOP_WAIT, work)
                    .await
                    .is_ok_and(|r| r.is_err())
            );
        }
        if status.is_pending() {
            assert!(
                tokio::time::timeout(SESSION_STOP_WAIT, next)
                    .await
                    .is_ok_and(|r| r.is_ok())
            );
        }
        p.reached(Point::WorkerDone, 3).await;
        assert!(
            tokio::time::timeout(SESSION_STOP_WAIT, hub.config_files_lock.lock())
                .await
                .is_ok()
        );
        assert_eq!(during, (false, Some(1), 0, 3));
        assert_eq!(after, (true, None, 1, 4));
        assert!(settled && held_before && held);
        assert_eq!(waiting, (true, 2, 1));
        assert_eq!(p.count(Point::ConfigWork), 2);
        assert_eq!(p.count(Point::WorkerDone), 3);
        check_cancelled(&hub, &x, &p, starts, std::slice::from_ref(&c));
    }

    #[tokio::test]
    async fn config_worker_keeps_only_config_guard() {
        worker_cut(true).await;
    }

    #[tokio::test]
    async fn dropped_request_leaves_guard_on_worker() {
        worker_cut(false).await;
    }

    fn run_driven<F: Future<Output = ()>>(slots: usize, work: impl FnOnce(Arc<CleanupClock>) -> F) {
        let clock = Arc::new(CleanupClock::default());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(slots)
            .build()
            .unwrap_or_else(|_| panic!("driver runtime"));
        // Catch outside block_on as well: ordinary Runtime::drop can wait forever
        // for an already running blocking job. Shutdown itself is not a join proof.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rt.block_on(work(clock.clone()));
        }));
        let d = clock.deadline();
        rt.shutdown_timeout(d.saturating_duration_since(Instant::now()));
        let expired = Instant::now() >= d;
        if let Err(failure) = result {
            if expired {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr(),
                    "driver: work failed; shutdown deadline exceeded"
                );
            }
            std::panic::resume_unwind(failure);
        }
        assert!(!expired, "driver shutdown deadline");
    }

    // Only after a timeout: the first poll did not consume the JoinHandle result.
    async fn reap_before<T>(
        task: &mut tokio::task::JoinHandle<T>,
        mark: TaskMark,
        d: Instant,
    ) -> Option<Result<T, tokio::task::JoinError>> {
        if Instant::now() >= d {
            return None;
        }
        let joined = tokio::time::timeout_at(d.into(), task).await.ok()?;
        mark.reaped();
        Some(joined)
    }

    async fn join_driver<T>(
        task: &mut tokio::task::JoinHandle<T>,
        mark: TaskMark,
        clock: &CleanupClock,
        kill: impl FnOnce(),
    ) -> T {
        match tokio::time::timeout(SESSION_STOP_WAIT, &mut *task).await {
            Ok(result) => {
                mark.reaped();
                match result {
                    Ok(value) => value,
                    Err(e) if e.is_panic() => panic!("driver panic"),
                    Err(_) => panic!("driver cancelled"),
                }
            }
            Err(_) => {
                let d = clock.deadline();
                kill();
                task.abort();
                match reap_before(task, mark, d).await {
                    None => panic!("driver timeout: not reaped"),
                    Some(Err(e)) if e.is_panic() => panic!("driver timeout: panic"),
                    Some(_) => panic!("driver timeout: reaped late"),
                }
            }
        }
    }

    #[test]
    fn blocking_driver_timeout_is_not_reaped() {
        struct Alive(Arc<AtomicBool>);
        impl Drop for Alive {
            fn drop(&mut self) {
                self.0.store(false, SeqCst);
            }
        }
        run_driven(1, |clock| async move {
            let (mut hub, _) = fixture(false).await;
            hub.owner.clock = clock.clone();
            let alive = Arc::new(AtomicBool::new(true));
            let guard = Alive(alive.clone());
            let (started, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = mpsc::channel();
            let mark = hub.task();
            let mut worker = tokio::task::spawn_blocking(move || {
                let _guard = guard;
                started.send(()).is_ok() && wait.recv_timeout(SESSION_STOP_WAIT).is_ok()
            });
            let running = matches!(
                tokio::time::timeout(SESSION_STOP_WAIT, ready).await,
                Ok(Ok(()))
            );
            let first = tokio::time::timeout_at(tokio::time::Instant::now(), &mut worker).await;
            if first.is_ok() {
                mark.reaped();
                panic!("blocking driver did not remain pending");
            }
            let d = clock.deadline();
            worker.abort();
            let retained = alive.load(SeqCst) && !worker.is_finished() && hub.owner.in_use();
            let released = release.send(()).is_ok();
            let joined = reap_before(&mut worker, mark, d).await;
            assert!(running && retained && released && matches!(joined, Some(Ok(true))));
            assert!(first.is_err() && !alive.load(SeqCst) && !hub.owner.in_use());
            assert!(clock.deadline() == d && Instant::now() < d);
        });
    }

    #[test]
    fn queued_config_cancel_releases_guard() {
        use futures_util::FutureExt;
        use std::panic::AssertUnwindSafe;
        use tokio::time::timeout;

        run_driven(1, |clock| async move {
            let (mut hub, x, _) = history().await;
            hub.owner.clock = clock.clone();
            let starts = hub.mcp.counts()[1];
            let c = hub.add_conn();
            let p = Probe::install(&hub, None);
            assert_eq!(load_state(&hub, &x, &c).await, (true, None, 1, 4));
            let guard = hub.config_files_lock.lock().await;
            let mut work = Box::pin(crate::api::attach_socket(&hub, &c, 1, attach_req(&x, true)));
            p.drive(&mut work, Point::ConfigWait, 1).await;
            assert_eq!(load_state(&hub, &x, &c).await, (false, Some(1), 0, 3));

            // Dropping the only sender also unblocks recv_timeout on unwind.
            let (release, wait) = mpsc::channel();
            let (started, ready) = tokio::sync::oneshot::channel();
            let mark = hub.task();
            let mut blocker = tokio::task::spawn_blocking(move || {
                started.send(()).is_ok() && wait.recv_timeout(SESSION_STOP_WAIT).is_ok()
            });
            let stage = AssertUnwindSafe(async {
                assert!(matches!(timeout(SESSION_STOP_WAIT, ready).await, Ok(Ok(()))));
                drop(guard);
                assert!(futures_util::poll!(&mut work).is_pending());
                assert!(hub.config_files_lock.try_lock().is_err());
                assert_eq!(load_state(&hub, &x, &c).await, (false, Some(1), 0, 3));
                c.kill.cancel();
                let status = futures_util::poll!(&mut work);
                let after = load_state(&hub, &x, &c).await;
                let held = hub.config_files_lock.try_lock().is_err();
                assert!(matches!(status, std::task::Poll::Ready(Err(e)) if e.message == "Connection closed."));
                assert_eq!(after, (true, None, 1, 4));
                assert!(held);
                assert_eq!(p.count(Point::ConfigWork), 0);
                assert_eq!(p.count(Point::ConfigSkipped), 0);
            }).catch_unwind().await;
            let stage_failed = stage.is_err();
            if stage_failed {
                c.kill.cancel();
            }
            let released = release.send(()).is_ok();
            let driver =
                AssertUnwindSafe(join_driver(&mut blocker, mark, &clock, || c.kill.cancel()))
                    .catch_unwind()
                    .await;
            let joined = matches!(driver, Ok(true));
            if let Err(failure) = stage {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr(),
                    "queued cancellation failed first: driver_failed={} released={released} joined={joined}",
                    driver.is_err()
                );
                std::panic::resume_unwind(failure);
            }
            if let Err(failure) = driver {
                std::panic::resume_unwind(failure);
            }
            assert!(
                joined && released,
                "blocking fixture: joined={joined} released={released}"
            );
            assert!(
                timeout(SESSION_STOP_WAIT, hub.config_files_lock.lock())
                    .await
                    .is_ok()
            );
            assert_eq!(p.count(Point::ConfigWait), 1);
            assert_eq!(p.count(Point::ConfigSkipped), 1);
            assert_eq!(p.count(Point::ConfigWork), 0);
            assert_eq!(p.count(Point::DbResult), 1);
            assert_eq!(p.count(Point::WorkerDone), 1);
            check_cancelled(&hub, &x, &p, starts, std::slice::from_ref(&c));
        });
    }

    async fn contenders(attach: bool, cancel_first: Option<bool>) {
        let (hub, x, y) = history().await;
        let p = Probe::install(&hub, Some(Point::DbResult));
        let release = Release(p.clone());
        let (c, other) = (hub.add_conn(), hub.add_conn());
        let mut first =
            std::pin::pin!(crate::api::attach_socket(&hub, &c, 1, attach_req(&x, true)));
        p.drive(&mut first, Point::DbResult, 1).await;
        let guard = hub.config_files_lock.lock().await;
        let mut second = std::pin::pin!(async {
            if attach {
                assert!(
                    crate::api::handle(&hub, &other, attach_req(&x, false))
                        .await
                        .is_ok()
                );
                hub.session(&x.id).expect("live")
            } else {
                get_or_load(&hub, &x.id)
                    .await
                    .unwrap_or_else(|_| panic!("ordinary"))
            }
        });
        p.drive(&mut second, Point::ConfigWait, 1).await;
        assert!(hub.session(&x.id).is_none());
        assert_eq!(load_refs(&hub, &x.id), Some(2));
        let mut status = std::task::Poll::Pending;
        if cancel_first == Some(true) {
            c.kill.cancel();
            status = futures_util::poll!(&mut first);
            assert!(hub.session(&x.id).is_none());
            assert_eq!(load_refs(&hub, &x.id), Some(1));
        }
        drop(guard);
        let winner = tokio::time::timeout(SESSION_STOP_WAIT, second)
            .await
            .expect("winner");
        if cancel_first == Some(false) {
            c.kill.cancel();
            status = futures_util::poll!(&mut first);
        }
        drop(release);
        p.reached(Point::WorkerDone, 3).await;
        if status.is_pending() {
            let res = tokio::time::timeout(SESSION_STOP_WAIT, first)
                .await
                .expect("first");
            assert!(res.is_ok() && cancel_first.is_none());
        } else {
            assert!(matches!(status, std::task::Poll::Ready(Err(_))) && cancel_first.is_some());
        }
        assert!(registered(&hub, &winner) && registered(&hub, &y));
        assert_eq!(p.initializations(), [1; 5]);
        assert!(winner.info().attached == if cancel_first.is_none() { 1 } else { 0 });
        assert!(hub.store.flush().is_ok() && !winner.lock().text_base.conflicted());
        assert!(!p.expired.load(SeqCst));
    }

    #[tokio::test]
    async fn cancelled_contender_keeps_shared_winner() {
        contenders(false, Some(true)).await;
    }

    #[tokio::test]
    async fn cancelled_contender_keeps_attach() {
        contenders(true, Some(true)).await;
    }

    #[tokio::test]
    async fn cancellation_after_ordinary_winner() {
        contenders(false, Some(false)).await;
    }

    #[tokio::test]
    async fn cancellation_after_attach_winner() {
        contenders(true, Some(false)).await;
    }

    #[tokio::test]
    async fn live_contenders_share_initialization() {
        contenders(true, None).await;
    }

    fn run_install_race(attach: bool, cancel: bool) {
        // Unlike the single-slot queue test, A itself occupies a blocking thread
        // while its nested loads and the coordinator's winner still need workers.
        run_driven(4, |clock| install_race(attach, cancel, clock));
    }

    async fn install_race(attach: bool, cancel: bool, clock: Arc<CleanupClock>) {
        use futures_util::FutureExt;
        use ref_proto::ServerFrame;
        use std::panic::AssertUnwindSafe;
        use tokio::time::timeout;

        let (mut hub, x, y) = history().await;
        hub.owner.clock = clock.clone();
        let starts = hub.mcp.counts()[1];
        assert!(x.info().closed_at.is_some() && registered(&hub, &y));
        let (a, b) = (hub.add_conn(), hub.add_conn());
        a.lock().hello = true;
        b.lock().hello = true;
        let p = Probe::install(&hub, Some(Point::Candidate));
        let release = Release(p.clone());
        let check_counts = |loads: usize, installs: usize, other: usize| {
            for point in [
                Point::DbResult,
                Point::ConfigWait,
                Point::ConfigWork,
                Point::Candidate,
            ] {
                assert_eq!(p.count(point), loads);
            }
            assert_eq!(p.count(Point::WorkerDone), 2 * loads);
            assert_eq!(p.initializations(), [installs; 5]);
            assert_eq!(p.entries(), [installs; 3]);
            assert_eq!(p.count(Point::Notified), installs);
            assert_eq!(hub.mcp.counts()[1], starts + installs);
            assert_eq!(p.count(Point::OtherWinner), other);
            assert_eq!(p.count(Point::Viewed), 0);
            assert!(!p.expired.load(SeqCst));
        };
        let check_winner = |winner: &Arc<Session>| {
            assert!(registered(&hub, winner) && registered(&hub, &y));
            assert!(winner.id == x.id && !Arc::ptr_eq(winner, &x));
            assert_eq!(winner.info().attached, 0);
            assert!(winner.info().goal.is_none());
            assert!(a.lock().watch.is_empty());
            assert!(a.lock().fg.is_empty());
            assert!(b.lock().fg.is_empty());
            assert_eq!(b.lock().watch.contains(&x.id), attach);
            for c in [&a, &b] {
                assert_eq!(c.attach_slots.available_permits(), 1);
                assert!(
                    c.out
                        .drain()
                        .iter()
                        .all(|f| matches!(f, ServerFrame::Sessions { .. }))
                );
            }
            assert_eq!(hub.attach_slots.available_permits(), 4);
        };

        // Drive just the load kernel on another thread. Its private lock must not
        // block this runtime's driver, B's database/config reads or the winner watcher.
        let runtime = tokio::runtime::Handle::current();
        let (h, sid, conn) = (hub.clone(), x.id.clone(), a.clone());
        let mark = hub.task();
        let mut first =
            tokio::task::spawn_blocking(move || runtime.block_on(load_for_attach(&h, &sid, &conn)));
        let stage = AssertUnwindSafe(async {
            p.reached(Point::Candidate, 1).await;
            assert!(hub.session(&x.id).is_none());
            check_counts(1, 0, 0);
            let winner = if attach {
                let request = crate::api::attach_socket(&hub, &b, 2, attach_req(&x, false));
                assert!(matches!(
                    timeout(SESSION_STOP_WAIT, request).await,
                    Ok(Ok(()))
                ));
                assert_eq!(b.attach_slots.available_permits(), 0);
                assert_eq!(hub.attach_slots.available_permits(), 3);
                let frames = b.out.drain();
                let mut business = frames
                    .iter()
                    .filter(|f| !matches!(f, ServerFrame::Sessions { .. }));
                assert!(matches!(business.next(), Some(ServerFrame::Response {
                    id: 2, ok: true, result, error: None, code: None,
                }) if result["snapshot"]["info"]["id"] == x.id));
                assert!(matches!(business.next(), Some(ServerFrame::Event {
                    session_id, event: SessionEvent::Info { .. },
                }) if session_id == &x.id));
                assert!(business.next().is_none());
                hub.session(&x.id).expect("registered attach winner")
            } else {
                timeout(SESSION_STOP_WAIT, get_or_load(&hub, &x.id))
                    .await
                    .expect("ordinary timeout")
                    .unwrap_or_else(|_| panic!("ordinary winner"))
            };
            check_winner(&winner);
            check_counts(2, 1, 0);
            assert!(!first.is_finished());
            winner
        })
        .catch_unwind()
        .await;
        // Kill inside the poll already past check_attach, never before Candidate.
        let stage_failed = stage.is_err();
        if cancel || stage_failed {
            a.kill.cancel();
        }
        drop(release);
        let driver = AssertUnwindSafe(join_driver(&mut first, mark, &clock, || a.kill.cancel()))
            .catch_unwind()
            .await;
        let winner = stage.unwrap_or_else(|failure| {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "winner stage failed first: driver_failed={}",
                driver.is_err()
            );
            std::panic::resume_unwind(failure);
        });
        let result = driver.unwrap_or_else(|failure| std::panic::resume_unwind(failure));
        if cancel {
            assert!(result.is_err_and(|e| e == "Connection closed."));
        } else {
            assert!(result.is_ok_and(|s| Arc::ptr_eq(&s, &winner)));
        }
        check_counts(2, 1, usize::from(!cancel));
        check_winner(&winner);
        assert!(hub.store.flush().is_ok());
        let saved = hub
            .store
            .load(&x.id)
            .unwrap_or_else(|_| panic!("reopened history"));
        assert!(saved.info.closed_at.is_none() && winner.info().closed_at.is_none());
        assert!(saved.messages.len() == 1 && saved.messages[0].id == x.lock().messages[0].id);
        assert!(saved.messages[0].raw_text() == "keep");
        assert!(!winner.lock().text_base.conflicted());
        check_counts(2, 1, usize::from(!cancel));
    }

    #[test]
    fn install_loser_returns_ordinary_winner() {
        run_install_race(false, false);
    }

    #[test]
    fn install_loser_returns_attach_winner() {
        run_install_race(true, false);
    }

    #[test]
    fn killed_install_loser_keeps_attach_winner() {
        run_install_race(true, true);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn entry_probe_counts_independent_calls() {
        let (hub, s) = fixture(false).await;
        let (other, t) = fixture(false).await;
        let p = Probe::install(&hub, None);
        let q = Probe::install(&other, None);
        let check = |expected: [usize; 3]| {
            assert_eq!(p.entries(), expected);
            assert_eq!(p.initializations(), [0; 5]);
        };
        let apply_same = |h: &Arc<Hub>, session: &Session| {
            let mut st = session.lock();
            let cfg = (*st.cfg).clone();
            assert_eq!(apply_reloaded_config(h, &mut st, cfg), (false, false));
        };
        check([0; 3]);
        apply_same(&hub, &s);
        check([1, 0, 0]);
        watch_text_conflict(&hub, &s);
        check([1, 1, 0]);
        persist(&hub, &s);
        check([1; 3]);

        assert_eq!(q.entries(), [0; 3]);
        apply_same(&other, &t);
        watch_text_conflict(&other, &t);
        persist(&other, &t);
        assert_eq!(q.entries(), [1; 3]);
        check([1; 3]);

        apply_same(&hub, &s);
        check([2, 1, 1]);
        watch_text_conflict(&hub, &s);
        check([2, 2, 1]);
        let (h, session) = (Arc::clone(&hub), s.clone());
        let mark = hub.task();
        let mut worker = tokio::spawn(async move {
            persist(&h, &session);
            std::thread::current().id()
        });
        let thread = join_driver(&mut worker, mark, &hub.owner.clock, || {}).await;
        assert!(thread != std::thread::current().id());
        check([2; 3]);
        assert_eq!(q.entries(), [1; 3]);
        assert_eq!(q.initializations(), [0; 5]);
        assert!(hub.store.flush().is_ok() && other.store.flush().is_ok());
        assert!(!s.lock().text_base.conflicted() && !t.lock().text_base.conflicted());
    }

    async fn attach_cut(point: &'static str, change: &str) {
        let (hub, x, y) = history().await;
        let c = hub.add_conn();
        c.lock().frontend = true;
        let p = Probe::install(&hub, None);
        let s = if point == "register" { &y } else { &x };
        let req = Request::Attach {
            session_id: s.id.clone(),
            foreground: true,
            limit: None,
            goal: Some(ref_proto::GoalUpdate {
                text: Some("goal".into()),
                files: None,
            }),
        };
        let (h, conn) = (hub.clone(), c.clone());
        let work = crate::hub::tests::paused(point, async move {
            crate::api::attach_socket(&h, &conn, 1, req).await
        });
        match change {
            "stop" => hub.shutdown.cancel(),
            "kill" => c.kill.cancel(),
            "role" => c.lock().readonly = true,
            "accepted" => {}
            _ => unreachable!(),
        }
        let accepted = change == "accepted";
        let result = work.finish();
        assert!(result.is_ok() == accepted);
        assert_eq!(p.initializations(), [usize::from(point == "installed"); 5]);
        assert_eq!(p.count(Point::Viewed), usize::from(accepted));
        assert!(hub.session(&x.id).is_some() == (point == "installed"));
        assert!(c.lock().watch.is_empty());
        assert!(c.lock().fg.contains(&s.id) == accepted);
        let live = hub.session(&s.id);
        if let Some(live) = &live {
            assert!(live.info().goal.is_some() == accepted);
            assert_eq!(live.info().attached, if accepted { 1 } else { 0 });
        }
        hub.remove_conn(c.id);
        if let Some(live) = live {
            assert!(live.info().goal.is_some() == accepted && live.info().attached == 0);
        }
        let frames = c.out.drain();
        assert_eq!(
            frames
                .iter()
                .filter(|f| matches!(f, ref_proto::ServerFrame::Response { ok: true, .. }))
                .count(),
            usize::from(accepted)
        );
        assert_eq!(hub.attach_slots.available_permits(), 4);
    }

    #[tokio::test]
    async fn attach_install_and_register_cuts() {
        attach_cut("install", "kill").await;
    }

    #[tokio::test]
    async fn stop_before_install() {
        attach_cut("install", "stop").await;
    }

    #[tokio::test]
    async fn kill_after_install_finishes_initialization() {
        attach_cut("installed", "kill").await;
    }

    #[tokio::test]
    async fn stop_before_register() {
        attach_cut("register", "stop").await;
    }

    #[tokio::test]
    async fn kill_before_register() {
        attach_cut("register", "kill").await;
    }

    #[tokio::test]
    async fn change_role_before_register() {
        attach_cut("register", "role").await;
    }

    #[tokio::test]
    async fn disconnect_after_accept_keeps_goal() {
        attach_cut("register", "accepted").await;
    }

    fn watcher_errors(c: &Conn) -> Vec<(String, String)> {
        use ref_proto::ServerFrame;
        c.out
            .drain()
            .into_iter()
            .filter_map(|f| match f {
                ServerFrame::Event {
                    session_id,
                    event: SessionEvent::Error { text },
                } => Some((session_id, text)),
                ServerFrame::Toast { .. }
                | ServerFrame::Response { .. }
                | ServerFrame::Event {
                    event: SessionEvent::Closed,
                    ..
                } => panic!("unexpected watcher frame"),
                _ => None,
            })
            .collect()
    }

    async fn stale_watcher(action: &str, barrier: bool) {
        let (hub, s) = if barrier {
            let (hub, s, db) = barrier_fixture(false, false).await;
            hub.close_db(db);
            (hub, s)
        } else {
            fixture(false).await
        };
        let base = s.lock().text_base.clone();
        assert!(registered(&hub, &s) && !base.conflicted());
        assert_eq!(s.lock().history_barrier, barrier);
        let p = Probe::install(&hub, Some(Point::WatchReady));
        let release = Release(p.clone());
        let clients = [hub.add_conn(), hub.add_conn(), hub.add_conn()];
        let [full, observer, all] = &clients;
        for c in &clients {
            c.lock().hello = true;
        }
        full.lock().watch.insert(s.id.clone());
        observer.lock().readonly = true;
        observer.lock().watch.insert(s.id.clone());
        all.lock().watch_all = true;
        let check_routes = |explicit: bool| {
            for (i, c) in clients.iter().enumerate() {
                let st = c.lock();
                assert!(st.hello && !c.kill.is_cancelled() && st.fg.is_empty());
                assert_eq!(st.readonly, i == 1);
                assert_eq!(st.watch_all, i == 2);
                assert_eq!(st.watch.contains(&s.id), i != 2 && explicit);
                assert_eq!(st.subscribed_to(&s.id), i == 2 || explicit);
            }
        };
        check_routes(true);
        for c in &clients {
            assert!(watcher_errors(c).is_empty());
        }
        base.mark_conflict();
        p.reached(Point::WatchReady, 1).await;
        match action {
            "replace" => {
                assert!(
                    hub.remove_session(&s.id)
                        .is_some_and(|old| Arc::ptr_eq(&old, &s))
                );
                check_routes(false);
                let replacement = Session::new(s.info(), vec![], Default::default(), false, false);
                assert!(!Arc::ptr_eq(&replacement, &s));
                hub.insert_session(replacement.clone());
                assert!(registered(&hub, &replacement) && !registered(&hub, &s));
                for c in [full, observer] {
                    assert!(c.lock().watch.insert(s.id.clone()));
                }
            }
            "base" => {
                s.lock().text_base = TextBase::fresh();
                assert!(registered(&hub, &s) && !Arc::ptr_eq(&s.lock().text_base, &base));
            }
            "stop" => hub.shutdown.cancel(),
            "closing" => s.lock().closed = true,
            "detach" => {
                for c in [full, observer] {
                    let req = Request::Detach {
                        session_id: s.id.clone(),
                    };
                    assert!(crate::api::handle(&hub, c, req).await.is_ok());
                }
            }
            _ => unreachable!(),
        }
        if action != "replace" {
            assert!(registered(&hub, &s));
        }
        assert_eq!(Arc::ptr_eq(&s.lock().text_base, &base), action != "base");
        check_routes(action != "detach");
        assert_eq!(p.count(Point::WatchDone), 0);
        for c in &clients {
            assert!(watcher_errors(c).is_empty());
        }
        drop(release);
        p.reached(Point::WatchDone, 1).await;
        assert!(base.conflicted()); // keep even the displaced base alive through WatchDone
        check_routes(action != "detach");
        assert_eq!(p.count(Point::WatchReady), 1);
        assert_eq!(p.count(Point::WatchDone), 1);
        let both = format!("{SAVE_CONFLICT}\n{}", crate::api::HISTORY_BARRIER);
        let batches = clients.each_ref().map(|c| watcher_errors(c));
        for (i, errors) in batches.into_iter().enumerate() {
            let expected = match (action, i) {
                ("closing", 1) if barrier => Some(both.as_str()),
                ("closing", _) | ("detach", 2) => Some(SAVE_CONFLICT),
                _ => None,
            };
            let expected: Vec<_> = expected
                .into_iter()
                .map(|text| (s.id.clone(), text.to_owned()))
                .collect();
            assert!(
                errors == expected,
                "watcher batch mismatch at recipient {i}"
            );
        }
        let weak = Arc::downgrade(&s);
        hub.remove_session(&s.id);
        drop(s);
        assert!(weak.upgrade().is_none());
        assert!(!p.expired.load(SeqCst));
    }

    #[tokio::test]
    async fn stale_conflict_watcher_is_silent() {
        stale_watcher("replace", false).await;
    }

    #[tokio::test]
    async fn changed_base_is_silent() {
        stale_watcher("base", false).await;
    }

    #[tokio::test]
    async fn stopped_watcher_is_silent() {
        stale_watcher("stop", false).await;
    }

    #[tokio::test]
    async fn temporary_close_still_warns() {
        stale_watcher("closing", false).await;
    }

    #[tokio::test]
    async fn detached_watcher_keeps_watch_all() {
        stale_watcher("detach", false).await;
    }

    #[tokio::test]
    async fn stale_barrier_watcher_is_silent() {
        stale_watcher("replace", true).await;
    }

    #[tokio::test]
    async fn changed_barrier_base_is_silent() {
        stale_watcher("base", true).await;
    }

    #[tokio::test]
    async fn stopped_barrier_watcher_is_silent() {
        stale_watcher("stop", true).await;
    }

    #[tokio::test]
    async fn temporary_barrier_close_still_warns() {
        stale_watcher("closing", true).await;
    }

    #[tokio::test]
    async fn detached_barrier_watcher_keeps_watch_all() {
        stale_watcher("detach", true).await;
    }

    #[tokio::test]
    async fn registration_and_retirement_have_no_unowned_interval() {
        let (hub, a) = fixture(false).await;
        let c = hub.add_conn();
        let (h, s, conn) = (hub.clone(), a.clone(), c.clone());
        let attach = crate::hub::tests::paused("register", async move {
            crate::api::handle(&h, &conn, attach_req(&s, true)).await
        });
        hub.remove_conn(c.id);
        assert!(attach.finish().is_err());
        assert!(a.info().attached == 0 && c.lock().fg.is_empty());
        let d = hub.add_conn();
        assert!(
            crate::api::handle(&hub, &d, attach_req(&a, true))
                .await
                .is_ok()
        );
        let edit = hub.update.session_edit().unwrap_or_else(|_| panic!("edit"));
        assert!(close_peer_in_edit(&hub, &a, &edit).await.is_err());
        let (h, s) = (hub.clone(), a.clone());
        let close =
            crate::hub::tests::paused("retiring", async move { close_session(&h, &s).await });
        assert!(hub.loadable_session(&a.id).is_err() && registered(&hub, &a));
        assert!(a.state.try_lock().is_err() && d.lock().fg.contains(&a.id));
        close.finish();
        assert!(!registered(&hub, &a) && !d.lock().fg.contains(&a.id));
    }

    #[tokio::test]
    async fn reopen_keeps_only_new_subscriptions() {
        use crate::api::handle;
        use ref_proto::ServerFrame;
        let (hub, a) = fixture(false).await;
        let [fg, watch, new, all, idle] = std::array::from_fn(|_| {
            let c = hub.add_conn();
            c.lock().hello = true;
            c
        });
        all.lock().watch_all = true;
        assert!(handle(&hub, &fg, attach_req(&a, true)).await.is_ok());
        assert!(handle(&hub, &watch, attach_req(&a, false)).await.is_ok());
        let closing = {
            let (h, s) = (hub.clone(), a.clone());
            crate::hub::tests::paused("unlinked", async move { close_session(&h, &s).await })
        };
        let raced = handle(&hub, &new, attach_req(&a, true)).await;
        closing.finish();
        for (c, count) in [(&fg, 1), (&watch, 1), (&new, 0), (&all, 1), (&idle, 0)] {
            assert_eq!(
                c.out
                    .drain()
                    .iter()
                    .filter(|f| matches!(
                        f,
                        ServerFrame::Event {
                            event: SessionEvent::Closed,
                            ..
                        }
                    ))
                    .count(),
                count
            );
        }
        if raced.is_err() {
            assert!(handle(&hub, &new, attach_req(&a, true)).await.is_ok());
        }
        let b = hub.session(&a.id).expect("replacement");
        close_session(&hub, &a).await;
        assert!(new.lock().fg.contains(&b.id) && b.info().attached == 1);
        assert!(raced.is_err() && !Arc::ptr_eq(&a, &b));
        assert!(!fg.lock().fg.contains(&b.id) && !watch.lock().watch.contains(&b.id));
        for front in [false, true, true, false] {
            assert!(handle(&hub, &watch, attach_req(&b, front)).await.is_ok());
        }
        assert_eq!(b.info().attached, 2);
        {
            let st = b.lock();
            hub.emit_message(&b.id, &st.messages[0]);
            hub.emit(&b.id, SessionEvent::Queue { messages: vec![] });
        }
        for (c, count) in [(&fg, 0), (&watch, 2), (&new, 2), (&all, 2), (&idle, 0)] {
            assert_eq!(
                c.out
                    .drain()
                    .iter()
                    .filter(|f| matches!(
                        f,
                        ServerFrame::Event {
                            event: SessionEvent::Message { .. } | SessionEvent::Queue { .. },
                            ..
                        }
                    ))
                    .count(),
                count
            );
        }
        for _ in 0..2 {
            let req = Request::Detach {
                session_id: b.id.clone(),
            };
            assert!(handle(&hub, &watch, req).await.is_ok());
            assert_eq!(b.info().attached, 1);
        }
        close_session(&hub, &b).await;
        assert!(handle(&hub, &new, attach_req(&a, true)).await.is_ok());
        assert_eq!(
            hub.session(&a.id).expect("second reopen").info().attached,
            1
        );
    }

    #[tokio::test]
    async fn disconnect_and_detach_cannot_debit_replacement() {
        use crate::api::handle;
        for point in ["disconnect", "detach"] {
            let (hub, a) = fixture(false).await;
            let c = hub.add_conn();
            c.lock().hello = true;
            assert!(handle(&hub, &c, attach_req(&a, true)).await.is_ok());
            let late = {
                let (h, old, session_id) = (hub.clone(), c.clone(), a.id.clone());
                crate::hub::tests::paused(point, async move {
                    if point == "disconnect" {
                        h.remove_conn(old.id);
                    } else {
                        assert!(
                            handle(&h, &old, Request::Detach { session_id })
                                .await
                                .is_ok()
                        );
                    }
                })
            };
            close_session(&hub, &a).await;
            let d = if point == "disconnect" {
                hub.add_conn()
            } else {
                c.clone()
            };
            d.lock().hello = true;
            assert!(handle(&hub, &d, attach_req(&a, true)).await.is_ok());
            d.out.drain();
            late.finish();
            assert!(d.lock().fg.contains(&a.id));
            assert_eq!(hub.session(&a.id).expect("replacement").info().attached, 1);
            assert!(
                !d.out
                    .drain()
                    .iter()
                    .any(|f| matches!(f, ref_proto::ServerFrame::Event { .. }))
            );
            hub.remove_conn(d.id);
            hub.remove_conn(d.id);
            assert_eq!(hub.session(&a.id).expect("replacement").info().attached, 0);
        }
    }

    #[tokio::test]
    async fn late_save_cannot_restore_withdrawn_queue() {
        let (hub, s) = fixture(false).await;
        let conn = hub.add_conn();
        conn.lock().hello = true;
        let queued = user_message(MessageSource::Human, "withdraw".into(), vec![]);
        s.lock().queue.push_back(queued.clone());
        persist(&hub, &s);
        assert!(hub.store.flush().is_ok());

        let (paused, ready) = mpsc::channel();
        let (resume, held) = mpsc::channel();
        let old = {
            let (hub, s) = (hub.clone(), s.clone());
            std::thread::spawn(move || {
                PAUSE.set(Some((paused, held)));
                persist(&hub, &s);
            })
        };
        ready.recv_timeout(SESSION_STOP_WAIT).unwrap();
        // If the snapshot is protected, the withdrawal cannot pass this point
        // until the old save is queued. Otherwise let it commit first.
        let locked = s.state.try_lock().is_err();
        if locked {
            resume.send(()).unwrap();
        }
        let req = Request::RemoveQueued {
            session_id: s.id.clone(),
            message_id: queued.id.clone(),
        };
        let response = crate::api::handle(&hub, &conn, req).await;
        if !locked {
            resume.send(()).unwrap();
        }
        assert!(old.join().is_ok());
        assert!(matches!(response, Ok(value) if value["removed"] == true));
        let check = || {
            let saved = hub.store.load(&s.id).unwrap_or_else(|_| panic!("history"));
            assert!(saved.messages.len() == 1 && saved.messages[0].raw_text() == "keep");
        };
        check();
        assert!(locked);
        close_session(&hub, &s).await;
        let stale = hub.load_ticket(&s.id).unwrap_or_else(|_| panic!("ticket"));
        let deleting = hub.begin_delete(&s.id).unwrap_or_else(|_| panic!("delete"));
        assert!(get_or_load(&hub, &s.id).await.is_err());
        assert!(hub.install_loaded(s.clone(), &stale).is_err());
        let during = hub.load_ticket(&s.id).unwrap_or_else(|_| panic!("ticket"));
        drop(deleting);
        assert!(hub.install_loaded(s.clone(), &during).is_err());
        let reopened = get_or_load(&hub, &s.id)
            .await
            .unwrap_or_else(|_| panic!("load"));
        assert!(!Arc::ptr_eq(&s, &reopened));
        let winner = hub
            .install_loaded(s.clone(), &stale)
            .unwrap_or_else(|_| panic!("winner"));
        assert!(Arc::ptr_eq(&winner, &reopened));
        assert!(!persist_locked(&hub, &s, &s.lock(), true));
        assert!(persist_locked(&hub, &reopened, &reopened.lock(), true));
        assert!(!reopened.lock().force_persist);
        s.lock().queue.push_back(queued);
        persist(&hub, &s);
        check();
        shutdown_all(&hub).await;
        check();
    }

    type Rows = Vec<Vec<rusqlite::types::Value>>;

    #[derive(Clone)]
    struct Frozen {
        info: SessionInfo,
        reported: bool,
        context_notice: bool,
        model_explicit: bool,
        messages: Vec<ref_proto::Message>,
        queue: Vec<ref_proto::Message>,
    }

    // These fixtures have no prefix or handoff. Keep both segments independent
    // of the writer's snapshot and of the database being checked.
    fn freeze_rows(st: &SessionState) -> Option<Frozen> {
        if st.window_start_seq != 0
            || st.handoff_queue.is_some()
            || st.history_barrier
            || st.dup_anchor.is_some()
        {
            return None;
        }
        let mut ids = std::collections::HashSet::new();
        for m in st.messages.iter().chain(&st.queue) {
            if m.id.is_empty()
                || !ids.insert(&m.id)
                || m.role != ref_proto::Role::User
                || !matches!(m.parts.as_slice(), [ref_proto::Part::Text { .. }])
            {
                return None;
            }
        }
        let mut info = st.info.clone();
        info.live = false;
        info.attached = 0;
        info.status = SessionStatus::Idle;
        info.busy_since = None;
        Some(Frozen {
            info,
            reported: st.reported,
            context_notice: st.context_notice,
            model_explicit: st.model_explicit,
            messages: st.messages.clone(),
            queue: st.queue.iter().cloned().collect(),
        })
    }

    fn stimulus(st: &SessionState, sid: &str, body: &[&str], queue: &[&str]) -> Option<Frozen> {
        let f = freeze_rows(st)?;
        let segment = |items: &[ref_proto::Message], names: &[&str]| {
            items.len() == names.len()
                && items.iter().zip(names).all(|(m, &name)| {
                    let source = if name == "tail" {
                        MessageSource::Reminder
                    } else {
                        MessageSource::Human
                    };
                    m.source == source && m.raw_text() == name
                })
        };
        (f.info.id == sid && segment(&f.messages, body) && segment(&f.queue, queue)).then_some(f)
    }

    fn memory_matches(st: &SessionState, f: &Frozen, drained: bool) -> bool {
        let m = f.messages.len();
        let q = f.queue.len();
        st.run.is_none()
            && st.handoff_queue.is_none()
            && st.info.id == f.info.id
            && st.messages.len() == if drained { m + q } else { m }
            && st.queue.len() == if drained { 0 } else { q }
            && st
                .messages
                .iter()
                .chain(&st.queue)
                .zip(f.messages.iter().chain(&f.queue))
                .all(|(a, b)| crate::session::same_handoff_message(a, b))
    }

    fn message_row(seq: usize, m: &ref_proto::Message) -> Vec<rusqlite::types::Value> {
        let meta = ref_proto::compute_layout_meta(seq as u64, m);
        vec![
            (seq as i64).into(),
            m.id.clone().into(),
            m.time.into(),
            serde_json::to_string(m)
                .unwrap_or_else(|_| panic!("message encoding"))
                .into(),
            serde_json::to_string(&meta)
                .unwrap_or_else(|_| panic!("layout encoding"))
                .into(),
        ]
    }

    fn matches_rows(actual: &[Vec<rusqlite::types::Value>], want: &Frozen) -> bool {
        use rusqlite::types::Value as V;
        let n = want.messages.len();
        if actual.len() != 1 + n + want.queue.len() || actual[0].len() != 12 {
            return false;
        }
        let i = &want.info;
        let extra = serde_json::json!({"reported":want.reported, "context_notice":want.context_notice,
            "model_explicit":want.model_explicit});
        let V::Text(raw) = &actual[0][7] else {
            return false;
        };
        if !serde_json::from_str::<serde_json::Value>(raw).is_ok_and(|v| v == extra) {
            return false;
        }
        if actual[0]
            != vec![
                V::Text(i.id.clone()),
                serde_json::to_string(i)
                    .unwrap_or_else(|_| panic!("info encoding"))
                    .into(),
                i.cwd.clone().into(),
                i.title.clone().into(),
                i.name.clone().into(),
                i.created_at.into(),
                i.updated_at.into(),
                raw.clone().into(),
                i.parent.clone().into(),
                i.pinned_at.into(),
                i.closed_at.into(),
                V::Null,
            ]
        {
            return false;
        }
        actual[1..].iter().enumerate().all(|(idx, row)| {
            let item = if idx < n {
                &want.messages[idx]
            } else {
                &want.queue[idx - n]
            };
            row.len() == 5 && *row == message_row(idx, item)
        })
    }

    fn reject_edits(rows: &Rows, f: &Frozen) {
        assert!(f.queue.len() == 2 && matches_rows(rows, f));
        let n = f.messages.len();
        let mut changed = rows.clone();
        changed.pop();
        assert!(!matches_rows(&changed, f));
        changed.clone_from(rows);
        changed.push(message_row(n + 2, &f.queue[1]));
        assert!(!matches_rows(&changed, f));
        changed.clone_from(rows);
        changed[n + 1] = message_row(n, &f.queue[1]);
        changed[n + 2] = message_row(n + 1, &f.queue[0]);
        assert!(!matches_rows(&changed, f));
        changed[n + 1] = rows[n + 1].clone();
        assert!(!matches_rows(&changed, f));
        changed.clone_from(rows);
        changed[0][10] = rusqlite::types::Value::Null;
        assert!(!matches_rows(&changed, f));
    }

    use final_probe::Gate;

    fn drive_final<T, F: Future<Output = T>>(
        run: impl FnOnce(Arc<CleanupClock>) -> F,
    ) -> Result<T, ()> {
        let mut result = None;
        let out = &mut result;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_driven(4, |clock| async move {
                *out = Some(run(clock).await);
            });
        }))
        .map_err(|_| ())?;
        result.ok_or(())
    }

    // No JoinHandle is available for these product jobs. Install before
    // PendingDb so an unobserved return vetoes deletion *after* close_db
    // has cleared its own busy bit, including on cancellation/unwind.
    struct RetainOnLoss<'a> {
        busy: &'a AtomicBool,
        pending: bool,
    }

    impl Drop for RetainOnLoss<'_> {
        fn drop(&mut self) {
            if self.pending {
                self.busy.store(true, SeqCst);
            }
        }
    }

    fn stamp(gate: &Gate) -> Option<Instant> {
        (gate.count() != 0).then(|| gate.at())
    }

    #[derive(Debug, PartialEq, Eq)]
    enum DiskClass {
        Old,
        New,
        Other,
        Unread,
    }

    #[derive(Debug, Default)]
    struct BudgetSide {
        before: Option<bool>,
        at_queue_conflict: Option<bool>,
        early: Option<(bool, usize, usize)>, // conflict, commits, receipts
        conflict: Option<bool>,
        memory: Option<bool>,
        counts: Option<[usize; 6]>, // queued, started, answered, received, skipped, committed
        live: Option<usize>,
        disk: Option<DiskClass>,
    }

    #[derive(Debug, Default)]
    struct BudgetRun {
        text: bool,
        first: Option<&'static str>,
        fixture: bool,
        locked: bool,
        timing: bool,
        unlock: Option<(Duration, Duration)>,
        live: Option<Duration>,
        rollback: bool,
        ended: bool,
        fence: Option<bool>,
        sides: [BudgetSide; 2],
        barriers: Option<[usize; 3]>,
        returned: Option<usize>,
        order: bool,
        elapsed: Option<Duration>,
        driver: bool,
        cleanup: bool,
    }

    impl BudgetRun {
        fn record(&mut self, ok: bool, stage: &'static str) -> bool {
            if !ok {
                self.first.get_or_insert(stage);
            }
            ok
        }

        fn passed(&self, text: bool) -> bool {
            self.text == text && self.driver && self.first.is_none() && self.fixture && self.locked && self.timing
                && self.rollback && self.ended && self.fence == Some(true) && self.order && self.cleanup
                && self.returned == Some(1) && self.barriers == Some([1, 1, 1])
                && self.sides.iter().enumerate().all(|(i, side)| {
                    side.before == Some(true) && side.at_queue_conflict == Some(false)
                        && side.early == Some((false, 0, 0)) && side.conflict == Some(false)
                        && side.memory == Some(true) && side.disk == Some(DiskClass::New)
                        && side.live.is_some_and(|n| if i == 0 { n > 0 } else { n == 0 })
                        && matches!(side.counts, Some([1, 1, 1, 1, 0, n]) if n > 0 && (i == 0 || n == 1))
                })
        }
    }

    struct SaveProbes {
        queued: Gate,
        started: Gate,
        answered: Gate,
        received: Gate,
        skipped: Gate,
        commits: Gate,
        live: Gate,
    }

    impl SaveProbes {
        fn new(path: &Path, sid: &str) -> Self {
            let probe = |point| arm(path, sid, point);
            Self {
                queued: probe(FP::CheckedQueued),
                started: probe(FP::CheckedStart),
                answered: probe(FP::Answered),
                received: probe(FP::Received),
                skipped: probe(FP::Skipped),
                commits: probe(FP::Committed),
                live: probe(FP::LiveStart),
            }
        }

        fn counts(&self) -> [usize; 6] {
            [
                self.queued.count(),
                self.started.count(),
                self.answered.count(),
                self.received.count(),
                self.skipped.count(),
                self.commits.count(),
            ]
        }
    }

    fn read_rows(db: &rusqlite::Connection, sid: &str) -> Option<Rows> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| disk(db, sid))).ok()
    }

    async fn budget_case(hub: &FixtureHub, r: &mut BudgetRun, clock: &CleanupClock) {
        new_live(hub).await;
        let Ok(pair) = <[_; 2]>::try_from(hub.sessions()) else {
            r.record(false, "pair");
            return;
        };
        let [s, idle] = &pair;
        let bases = pair.each_ref().map(|x| x.lock().text_base.clone());
        let old = pair.each_ref().map(|x| {
            let mut st = x.lock();
            st.messages.clear();
            st.push_message(user_message(MessageSource::Human, "old".into(), vec![]));
            let f = stimulus(&st, &x.id, &["old"], &[])?;
            persist_locked(hub, x, &st, false).then_some(f)
        });
        let lease = hub
            .store
            .reference_lease()
            .is_ok_and(|shared| shared != r.text);
        if !r.record(lease, "lease") {
            return;
        }
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: false,
        };
        let mut connection = PendingDb {
            hub,
            db: Some(hub.connect()),
        };
        let db = connection.db.as_mut().unwrap();
        let before = pair.each_ref().map(|x| read_rows(db, &x.id));
        for i in 0..2 {
            let valid = before[i]
                .as_ref()
                .zip(old[i].as_ref())
                .is_some_and(|(a, f)| matches_rows(a, f))
                && !bases[i].conflicted();
            r.sides[i].before = Some(valid);
            r.record(valid, "old");
        }
        if r.first.is_some() {
            return;
        }
        let idle_want = {
            let mut st = idle.lock();
            for body in ["idle", "idle two"] {
                st.queue
                    .push_back(user_message(MessageSource::Human, body.into(), vec![]));
            }
            stimulus(&st, &idle.id, &["old"], &["idle", "idle two"])
        };
        if !r.record(idle_want.is_some(), "idle") {
            return;
        }
        let draft = Arc::new(OnceLock::new());
        let send = draft.clone();
        let mut main_want = None;
        let path = &hub.store.path;
        let start = arm(path, "", FP::Start);
        let settled = arm(path, "", FP::Settled);
        let waiting = arm(path, &s.id, FP::WaitingRun);
        let saves = pair.each_ref().map(|x| SaveProbes::new(path, &x.id));
        let barrier = BarrierProbes::new(path, false);
        // Drop also rolls back on unwind. No synchronous Store calls under B.
        let Ok(lock) = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        else {
            r.record(false, "lock");
            return;
        };
        r.locked = true;
        retain.pending = true;
        let (release, stop) = tokio::sync::oneshot::channel();
        let (go, finish) = tokio::sync::oneshot::channel();
        let (abort, aborted) = tokio::sync::oneshot::channel();
        let started = crate::engine::start_custom_run(hub, s, move |h, x, cancel| async move {
            cancel.cancelled().await;
            let _ = abort.send(());
            if stop.await.is_err() {
                return;
            }
            {
                let mut st = x.lock();
                st.push_message(user_message(MessageSource::Human, "new".into(), vec![]));
                st.queue
                    .push_back(user_message(MessageSource::Reminder, "tail".into(), vec![]));
                if let Some(f) = stimulus(&st, &x.id, &["old", "new"], &["tail"]) {
                    let _ = send.set(f);
                }
            }
            persist(&h, &x);
            let _ = finish.await;
        })
        .is_ok();
        if !r.record(started, "custom") {
            r.rollback = lock.rollback().is_ok();
            retain.pending = !r.rollback;
            return;
        }
        hub.shutdown.cancel();
        let entered = Instant::now();
        let control = async {
            // Failed handshakes disconnect BOTH senders and still roll back.
            let sequence = async {
                let limit = entered + SESSION_STOP_WAIT;
                if !settled.seen_before(1, limit).await {
                    return Err("settled");
                }
                let t = settled.at();
                let stop_at = (t + SHUTDOWN_WAIT).min(limit);
                if !matches!(
                    tokio::time::timeout_at(stop_at.into(), aborted).await,
                    Ok(Ok(()))
                ) || !waiting.seen_before(1, stop_at).await
                {
                    return Err("abort");
                }
                let target = t + Duration::from_millis(4500);
                tokio::time::sleep_until(target.into()).await;
                if Instant::now() >= stop_at || release.send(()).is_err() {
                    return Err("release");
                }
                if !saves[0].live.seen_before(1, stop_at).await || go.send(()).is_err() {
                    return Err("live");
                }
                for p in &saves {
                    if !p.queued.seen_before(1, stop_at).await {
                        return Err("queue");
                    }
                }
                let live = saves[0].live.at();
                r.live = live.checked_duration_since(t);
                if waiting.at() > live
                    || live < target
                    || live > saves[0].queued.at()
                    || saves[0].queued.at() > saves[1].queued.at()
                {
                    return Err("sequence");
                }
                for (i, base) in bases.iter().enumerate() {
                    let conflict = base.conflicted();
                    r.sides[i].at_queue_conflict = Some(conflict);
                    r.record(!conflict, "queue conflict");
                }
                {
                    let st = s.lock();
                    if let Some(mut f) = draft.get().cloned()
                        && memory_matches(&st, &f, true)
                        && Arc::ptr_eq(&bases[0], &st.text_base)
                    {
                        f.info.updated_at = st.info.updated_at;
                        main_want = Some(f);
                    }
                }
                r.fixture = main_want.is_some()
                    && idle_want.as_ref().is_some_and(|f| {
                        let st = idle.lock();
                        memory_matches(&st, f, false) && Arc::ptr_eq(&bases[1], &st.text_base)
                    });
                r.record(r.fixture, "frozen");
                tokio::time::sleep_until((t + Duration::from_millis(5500)).into()).await;
                Ok((t, live))
            }
            .await;
            if let Err(stage) = sequence {
                r.record(false, stage);
                let _ = clock.deadline();
            }
            for i in 0..2 {
                let early = (
                    bases[i].conflicted(),
                    saves[i].commits.count(),
                    saves[i].received.count(),
                );
                r.sides[i].early = Some(early);
                r.record(early == (false, 0, 0), "early");
            }
            let unlock = Instant::now();
            r.rollback = lock.rollback().is_ok();
            let unlocked = Instant::now();
            r.record(r.rollback, "rollback");
            if let Ok((t, live)) = sequence {
                r.unlock = Some((unlock - t, unlocked - t));
                r.timing =
                    unlock >= t + Duration::from_millis(5500) && unlocked - live < SHUTDOWN_WAIT;
                r.record(r.timing, "lock window");
            }
        };
        tokio::join!(shutdown_all(hub), control);
        let d = clock.deadline();
        r.rollback &= db.is_autocommit();
        r.record(r.rollback, "transaction");
        let idle_run = matches!(
            tokio::time::timeout_at(
                d.into(),
                crate::engine::wait_idle(s, d.saturating_duration_since(Instant::now()))
            )
            .await,
            Ok(true)
        );
        // A missing confirmation must not suppress either final read. Only
        // missing execution/retirement evidence prevents further business I/O.
        let returned = barrier.returned.seen_before(1, d).await;
        r.returned = Some(barrier.returned.count());
        r.ended = idle_run && returned && Instant::now() < d;
        r.record(r.ended, "return");
        if !r.rollback || !r.ended {
            return;
        }
        retain.pending = false;
        r.fence = final_probe::fence(&hub.store, &s.id, d).ok();
        r.record(r.fence == Some(true), "fence");
        let wants = [main_want, idle_want];
        for i in 0..2 {
            let st = pair[i].lock();
            let conflict = bases[i].conflicted();
            let memory = Arc::ptr_eq(&bases[i], &st.text_base)
                && registered(hub, &pair[i])
                && wants[i]
                    .as_ref()
                    .is_some_and(|f| memory_matches(&st, f, i == 0));
            drop(st);
            let counts = saves[i].counts();
            let live = saves[i].live.count();
            let side = &mut r.sides[i];
            side.counts = Some(counts);
            side.live = Some(live);
            side.conflict = Some(conflict);
            side.memory = Some(memory);
            r.record(!conflict && memory, "memory");
            r.record(
                matches!(counts, [1, 1, 1, 1, 0, n] if n > 0 && (i == 0 || n == 1))
                    && (live > 0) == (i == 0),
                "receipts",
            );
        }
        r.barriers = Some(barrier.counts());
        r.record(
            r.barriers == Some([1, 1, 1])
                && barrier.returned.count() == 1
                && barrier.waiting.count() == 1,
            "barrier",
        );
        let end = stamp(&barrier.flushed);
        r.elapsed = end.and_then(|at| at.checked_duration_since(entered));
        r.order = start.count() == 1
            && settled.count() == 1
            && waiting.count() == 1
            && barrier.after_checked(&saves[1].queued, entered + SHUTDOWN_TIMEOUT)
            && matches!((stamp(&saves[0].commits), stamp(&saves[0].received),
                stamp(&saves[1].received), end, stamp(&start)),
                (Some(c), Some(a), Some(b), Some(f), Some(t)) if c <= a && a <= b && b <= f
                    && entered <= t && f < entered + SHUTDOWN_TIMEOUT);
        r.record(r.order, "order");
        if r.fence.is_none() {
            return;
        }
        for i in 0..2 {
            let class = match read_rows(db, &pair[i].id) {
                None => DiskClass::Unread,
                Some(rows) if before[i].as_ref() == Some(&rows) => DiskClass::Old,
                Some(rows) if wants[i].as_ref().is_some_and(|f| matches_rows(&rows, f)) => {
                    DiskClass::New
                }
                Some(_) => DiskClass::Other,
            };
            r.record(
                class == DiskClass::New,
                if i == 0 { "main rows" } else { "idle rows" },
            );
            r.sides[i].disk = Some(class);
        }
    }

    async fn budget_run(text: bool, clock: Arc<CleanupClock>) -> BudgetRun {
        let (mut hub, _) = fixture(text).await;
        hub.owner.clock = clock.clone();
        let mut report = BudgetRun {
            text,
            ..Default::default()
        };
        use futures_util::FutureExt;
        let observed = std::panic::AssertUnwindSafe(budget_case(&hub, &mut report, &clock))
            .catch_unwind()
            .await;
        report.record(observed.is_ok(), "observation panic");
        let FixtureHub { inner, mut owner } = hub;
        drop(inner);
        report.cleanup = owner.finish(clock.deadline()).is_ok();
        report.record(report.cleanup, "cleanup");
        report
    }

    fn collect_budget(text: bool) -> BudgetRun {
        // Preserve the completed report even if bounded runtime shutdown fails.
        let mut report = BudgetRun {
            text,
            ..Default::default()
        };
        let out = &mut report;
        let driver = drive_final(|clock| async move {
            *out = budget_run(text, clock).await;
        });
        report.driver = driver.is_ok();
        report.record(report.driver, "driver");
        report
    }

    #[test]
    fn shutdown_run_budget_is_not_save_budget() {
        let shared = collect_budget(false);
        let text = if shared.driver && shared.cleanup {
            Some(collect_budget(true))
        } else {
            None
        }; // Unsafe isolation or an outstanding job: stop, never retry.
        let a = shared.passed(false);
        let b = text.as_ref().is_some_and(|r| r.passed(true));
        assert!(a && b, "Shared={shared:?} TextOnly={text:?}");
    }

    struct BarrierProbes {
        sent: Gate,
        dispatched: Gate,
        flushed: Gate,
        waiting: Gate,
        returned: Gate,
    }

    impl BarrierProbes {
        fn new(path: &Path, hold: bool) -> Self {
            Self {
                sent: arm(path, "", FP::FlushQueued),
                dispatched: if hold {
                    pause(path, "", FP::Flush)
                } else {
                    arm(path, "", FP::Flush)
                },
                flushed: arm(path, "", FP::Flushed),
                waiting: arm(path, "", FP::AwaitBarrier),
                returned: arm(path, "", FP::WorkerReturned),
            }
        }

        fn counts(&self) -> [usize; 3] {
            [
                self.sent.count(),
                self.dispatched.count(),
                self.flushed.count(),
            ]
        }

        fn after_checked(&self, last: &Gate, d: Instant) -> bool {
            matches!((stamp(last), stamp(&self.sent)), (Some(q), Some(f)) if q <= f && f < d)
        }

        // Before the deadline bracket is early; inside it we cannot prove
        // expiry. The 250 ms observation window never goes to wait_final.
        async fn held_return(&self, blocked: &Gate, low: Instant, high: Instant) -> bool {
            let Some(at) = stamp(blocked) else {
                return false;
            };
            let until = (high + Duration::from_millis(250)).min(at + Duration::from_secs(22));
            let seen = self.returned.seen_before(1, until).await;
            let Some(end) = stamp(&self.returned) else {
                eprintln!("shutdown: missing return");
                return false;
            };
            if end < low {
                eprintln!("shutdown: early return");
                return false;
            }
            if end < high {
                eprintln!("shutdown: ambiguous expiry");
                return false;
            }
            if !seen || end >= until {
                eprintln!("shutdown: late or duplicate return");
                return false;
            }
            blocked.count() == 1 && blocked.reached(Duration::ZERO)
        }

        async fn release_and_drain(
            &self,
            hub: &FixtureHub,
            blocked: &Gate,
            sid: &str,
            observed: bool,
            retain: &mut RetainOnLoss<'_>,
        ) -> Option<bool> {
            let d = hub.owner.clock.deadline();
            blocked.release();
            // A late return only makes retirement safe. Never use it to
            // recover a missing held-gate result, or as permission to read.
            if !self.returned.seen_before(1, d).await {
                return None;
            }
            retain.pending = false;
            if !observed {
                return None;
            }
            final_probe::fence(&hub.store, sid, d).ok()
        }
    }

    fn entered_wait(gate: &Gate, deadline: Instant) -> bool {
        gate.count() == 1
            && gate.reached(Duration::ZERO)
            && gate.at() + Duration::from_millis(10) < deadline
    }

    async fn receipt_cut(only_flush: bool, clock: Arc<CleanupClock>) -> bool {
        let (mut hub, _) = fixture(false).await;
        hub.owner.clock = clock;
        new_live(&hub).await;
        if hub.store.reference_lease() != Ok(true) {
            return false;
        }
        let Ok(pair) = <[_; 2]>::try_from(hub.sessions()) else {
            return false;
        };
        let bases = pair.each_ref().map(|x| {
            let mut st = x.lock();
            st.force_persist = true;
            st.text_base.clone()
        });
        if bases.iter().any(|b| b.conflicted()) {
            return false;
        }
        let path = &hub.store.path;
        let saves = pair.each_ref().map(|x| SaveProbes::new(path, &x.id));
        let waits = pair.each_ref().map(|x| arm(path, &x.id, FP::AwaitSave));
        let second = &pair[1].id;
        let barrier = BarrierProbes::new(path, only_flush);
        let answer = (!only_flush).then(|| pause(path, second, FP::BeforeAnswer));
        let blocked = answer.as_ref().unwrap_or(&barrier.dispatched);
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: true,
        };
        hub.shutdown.cancel();
        let mut guard = FinalGuard {
            phase: FinalPhase::Freeze,
            slots: vec![],
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let _ =
            tokio::time::timeout_at(deadline, shutdown_all_until(&hub, deadline, &mut guard)).await;
        let d = deadline.into_std();
        let due = Instant::now() >= d && guard.phase == FinalPhase::Receipts;
        let slots = guard.slots.clone();
        let bound = slots.len() == 2
            && slots.iter().enumerate().all(|(i, slot)| {
                Arc::ptr_eq(&slot.base, &bases[i]) && slot.probe.1 == pair[i].id && slot.force
            });
        drop(guard);
        let fixed = |released: bool| {
            let n = usize::from(only_flush);
            bound
                && slots.iter().enumerate().all(|(i, slot)| {
                    let ok = i == 0 || only_flush;
                    let state_ok = if ok {
                        matches!(
                            slot.state.get(),
                            Some(FinalState::Confirmed(SaveResult::Committed))
                        )
                    } else {
                        matches!(slot.state.get(), Some(FinalState::Unconfirmed))
                    };
                    state_ok
                        && Arc::ptr_eq(&pair[i].lock().text_base, &bases[i])
                        && bases[i].conflicted() != ok
                        && registered(&hub, &pair[i])
                        && entered_wait(&waits[i], d)
                        && saves[i].live.count() == 0
                })
                && saves[0].counts() == [1, 1, 1, 1, 0, 1]
                && saves[1].counts() == [1, 1, usize::from(released || only_flush), n, 0, 1]
                && barrier.counts() == [1, usize::from(released || only_flush), 0]
                && barrier.after_checked(&saves[1].queued, d)
                && matches!((stamp(&saves[0].queued), stamp(&saves[1].queued)),
                    (Some(first), Some(last)) if first <= last)
                && barrier.waiting.count() == n
                && (!only_flush || entered_wait(&barrier.waiting, d))
                && entered_wait(blocked, d)
        };
        let initial = due && fixed(false);
        let observed = initial && barrier.held_return(blocked, d, d).await;
        let held = observed && fixed(false) && barrier.returned.count() == 1;
        let parent = barrier
            .release_and_drain(&hub, blocked, second, observed, &mut retain)
            .await;
        held && parent == Some(true) && fixed(true) && barrier.returned.count() == 1
    }

    async fn staged_drop(clock: Arc<CleanupClock>) -> bool {
        let (mut hub, s) = fixture(true).await;
        hub.owner.clock = clock;
        if hub.store.reference_lease() != Ok(false)
            || hub.sessions().len() != 1
            || !registered(&hub, &s)
        {
            return false;
        }
        let base = s.lock().text_base.clone();
        if base.conflicted() {
            return false;
        }
        let path = &hub.store.path;
        let start = arm(path, "", FP::Start);
        let gate = pause(path, &s.id, FP::Staged);
        let wait = arm(path, &s.id, FP::AwaitSave);
        let save = SaveProbes::new(path, &s.id);
        let barrier = BarrierProbes::new(path, false);
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: true,
        };
        hub.shutdown.cancel();
        let mut work = Box::pin(shutdown_all(&hub));
        let entered = Instant::now();
        let limit = entered + SESSION_STOP_WAIT;
        let both = tokio::select! {
            _ = &mut work => false,
            ready = async { gate.seen_before(1, limit).await && wait.seen_before(1, limit).await } => ready,
        };
        let low = entered + SHUTDOWN_TIMEOUT;
        let high = stamp(&start).map(|t| t + SHUTDOWN_TIMEOUT);
        let ready = both
            && start.count() == 1
            && high.is_some_and(|d| d >= low)
            && barrier.returned.count() == 0
            && !base.conflicted()
            && Arc::ptr_eq(&s.lock().text_base, &base)
            && Instant::now() < limit;
        drop(work);
        let sealed = base.conflicted() && Instant::now() < limit;
        let fixed = |released: bool| {
            let n = usize::from(released);
            base.conflicted()
                && Arc::ptr_eq(&s.lock().text_base, &base)
                && registered(&hub, &s)
                && entered_wait(&wait, low)
                && entered_wait(&gate, low)
                && save.counts() == [1, 1, n, 0, 0, 0]
                && save.live.count() == 0
                && barrier.waiting.count() == 0
                && barrier.counts() == [1, n, 0]
                && barrier.after_checked(&save.queued, low)
        };
        let initial = ready && sealed && fixed(false);
        let observed = match high {
            Some(d) if initial => barrier.held_return(&gate, low, d).await,
            _ => false,
        };
        let held = observed && fixed(false) && barrier.returned.count() == 1;
        let parent = barrier
            .release_and_drain(&hub, &gate, &s.id, observed, &mut retain)
            .await;
        held && parent == Some(false) && fixed(true) && barrier.returned.count() == 1
    }

    async fn delayed_worker(clock: Arc<CleanupClock>) {
        let (mut hub, s) = fixture(false).await;
        hub.owner.clock = clock.clone();
        let answer = arm(&hub.store.path, &s.id, FP::Answered);
        let flush = arm(&hub.store.path, "", FP::Flush);
        let received = arm(&hub.store.path, &s.id, FP::Received);
        let returned = arm(&hub.store.path, "", FP::WorkerReturned);
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: false,
        };
        let (go, held) = mpsc::sync_channel::<()>(1);
        let (started, ready) = tokio::sync::oneshot::channel();
        let mark = hub.task();
        let mut blocker = tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            held.recv_timeout(SESSION_STOP_WAIT).is_ok()
        });
        let ready = matches!(
            tokio::time::timeout(SESSION_STOP_WAIT, ready).await,
            Ok(Ok(()))
        );
        let held = if ready {
            retain.pending = true;
            hub.shutdown.cancel();
            let mut shutdown = Box::pin(shutdown_all(&hub));
            let seen = tokio::select! {
                seen = flush.seen_before(1, Instant::now() + SESSION_STOP_WAIT) => seen,
                _ = &mut shutdown => false,
            };
            let waiting = seen
                && answer.count() == 1
                && !s.lock().text_base.conflicted()
                && returned.count() == 0;
            drop(shutdown);
            waiting && s.lock().text_base.conflicted()
        } else {
            false
        };
        let released = go.send(()).is_ok();
        if !held || !released {
            let d = clock.deadline();
            blocker.abort();
            let reaped = reap_before(&mut blocker, mark, d).await.is_some();
            if retain.pending && returned.seen_before(1, d).await {
                retain.pending = false;
            }
            panic!("single slot handshake: reaped={reaped}");
        }
        let finished = join_driver(&mut blocker, mark, &clock, || {}).await;
        let mark = hub.task();
        let mut sentinel = tokio::task::spawn_blocking(|| ());
        join_driver(&mut sentinel, mark, &clock, || {}).await;
        retain.pending = returned.count() != 1;
        assert!(
            finished && !retain.pending && received.count() == 0 && s.lock().text_base.conflicted()
        );
    }

    async fn expired_receivers(clock: Arc<CleanupClock>) {
        use std::time::Instant;
        let (mut hub, s) = fixture(false).await;
        hub.owner.clock = clock;
        let make_slot = |force| {
            Arc::new(FinalSlot {
                base: s.lock().text_base.clone(),
                force,
                state: std::sync::OnceLock::new(),
                probe: (hub.store.path.clone(), s.id.clone()),
            })
        };
        let slot = make_slot(false);
        let wait = enqueue_checked_locked(&hub, &s, &s.lock(), false, None).unwrap();
        let flush = hub.store.queue_flush().unwrap();
        assert!(hub.store.flush().is_ok()); // Both channels are already ready.
        let expired = Instant::now();
        assert!(enqueue_checked_locked(&hub, &s, &s.lock(), false, Some(expired.into())).is_err());
        assert!(!wait_final(
            vec![(slot.clone(), wait)],
            Some(flush),
            expired
        ));
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(())).unwrap();
        assert!(!wait_final(vec![], Some(rx), expired));
        let (tx, rx) = mpsc::channel();
        drop(tx);
        assert!(!wait_final(
            vec![],
            Some(rx),
            Instant::now() + SESSION_STOP_WAIT
        ));
        assert!(slot.state.get().is_none() && !slot.base.conflicted());
        let forced = make_slot(true);
        forced.finish(Some(SaveResult::SkippedEmpty));
        forced.finish(Some(SaveResult::Committed));
        assert!(
            matches!(forced.state.get(), Some(FinalState::Unconfirmed)) && forced.base.conflicted()
        );
        slot.finish(Some(SaveResult::Committed));
        assert!(matches!(slot.state.get(), Some(FinalState::Unconfirmed)));
    }

    async fn short_stop_and_failed_receipt(clock: Arc<CleanupClock>) {
        let (mut hub, seeded) = fixture(false).await;
        hub.owner.clock = clock;
        new_live(&hub).await;
        let [first, second]: [_; 2] = hub.sessions().try_into().ok().expect("pair");
        first.lock().info.title = "reject".into();
        first.lock().force_persist = true;
        second.lock().force_persist = true;
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: true,
        };
        let (release, done) = tokio::sync::oneshot::channel::<()>();
        assert!(
            crate::engine::start_custom_run(&hub, &second, move |_, _, _| async move {
                let _ = done.await;
            })
            .is_ok()
        );
        let body: &[&str] = if Arc::ptr_eq(&second, &seeded) {
            &["keep"]
        } else {
            &[]
        };
        let want = stimulus(&second.lock(), &second.id, body, &[]).expect("active fixture");
        let path = &hub.store.path;
        assert!(hub.store.flush().is_ok());
        let connection = PendingDb {
            hub: &hub,
            db: Some(hub.connect()),
        };
        let db = connection.db.as_ref().unwrap();
        db.execute_batch(
            "CREATE TRIGGER refuse BEFORE INSERT ON sessions WHEN NEW.title='reject'
            BEGIN SELECT RAISE(ABORT,'probe-abort'); END",
        )
        .unwrap();
        let stopped = arm(path, &second.id, FP::WaitingRun);
        let flushed = arm(path, "", FP::Flushed);
        hub.shutdown.cancel();
        let mut guard = FinalGuard {
            phase: FinalPhase::Freeze,
            slots: vec![],
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        assert!(
            tokio::time::timeout_at(deadline, shutdown_all_until(&hub, deadline, &mut guard))
                .await
                .is_ok()
        );
        assert!(guard.phase == FinalPhase::Done && stopped.count() == 0 && flushed.count() == 1);
        assert!(matches!(
            guard.slots[0].state.get(),
            Some(FinalState::Unconfirmed)
        ));
        assert!(matches!(
            guard.slots[1].state.get(),
            Some(FinalState::Confirmed(SaveResult::Committed))
        ));
        assert!(first.lock().text_base.conflicted() && disk(db, &first.id).is_empty());
        assert!(second.lock().run.is_some());
        assert!(matches_rows(&disk(db, &second.id), &want));
        assert!(
            release.send(()).is_ok() && crate::engine::wait_idle(&second, SESSION_STOP_WAIT).await
        );
        drop(connection);
        retain.pending = false;
    }

    #[test]
    fn shutdown_spends_one_deadline() {
        run_driven(4, expired_receivers);
        run_driven(4, short_stop_and_failed_receipt);
        let save = drive_final(|clock| receipt_cut(false, clock)).expect("second answer driver");
        let flush = drive_final(|clock| receipt_cut(true, clock)).expect("barrier driver");
        run_driven(1, delayed_worker);
        run_driven(4, |clock| async move {
            let (mut hub, s) = fixture(false).await;
            hub.owner.clock = clock;
            let edit = hub.update.session_edit().unwrap_or_else(|_| panic!("edit"));
            let start = arm(&hub.store.path, "", FP::Start);
            let settled = arm(&hub.store.path, "", FP::Settled);
            let queued = arm(&hub.store.path, &s.id, FP::CheckedQueued);
            hub.shutdown.cancel();
            let entered = std::time::Instant::now();
            assert!(
                tokio::time::timeout(Duration::from_secs(17), shutdown_all(&hub))
                    .await
                    .is_ok()
            );
            drop(edit);
            assert!(start.count() == 1 && entered.elapsed() >= SHUTDOWN_TIMEOUT);
            assert!(hub.store.flush().is_ok() && settled.count() == 0 && queued.count() == 0);
            assert!(!s.lock().text_base.conflicted() && !hub.store.exists(&s.id));
        });
        run_driven(4, |clock| async move {
            let (mut hub, s) = fixture(false).await;
            hub.owner.clock = clock;
            let mut retain = RetainOnLoss {
                busy: &hub.owner.busy,
                pending: true,
            };
            let returned = arm(&hub.store.path, "", FP::WorkerReturned);
            let other = new_live(&hub).await;
            other
                .lock()
                .messages
                .push(user_message(MessageSource::Human, "second".into(), vec![]));
            let mut held = Vec::new();
            for x in [&s, &other] {
                let (tx, rx) = tokio::sync::oneshot::channel::<()>();
                assert!(
                    crate::engine::start_custom_run(&hub, x, move |_, _, _| async move {
                        let _ = rx.await;
                    })
                    .is_ok()
                );
                held.push((tx, arm(&hub.store.path, &x.id, FP::Received)));
            }
            let frozen = [
                stimulus(&s.lock(), &s.id, &["keep"], &[]).expect("active seed"),
                stimulus(&other.lock(), &other.id, &["second"], &[]).expect("active peer"),
            ];
            let edit = hub.update.session_edit().unwrap_or_else(|_| panic!("edit"));
            let settled = arm(&hub.store.path, "", FP::Settled);
            hub.shutdown.cancel();
            let mut work = Box::pin(shutdown_all(&hub));
            assert!(futures_util::poll!(&mut work).is_pending());
            for x in [&s, &other] {
                assert!(x.lock().run.as_ref().unwrap().cancel.is_cancelled());
            }
            assert_eq!(settled.count(), 0);
            drop(edit);
            assert!(
                tokio::time::timeout(Duration::from_secs(8), work)
                    .await
                    .is_ok()
            );
            assert!(settled.at().elapsed() >= SHUTDOWN_WAIT);
            assert!(returned.count() == 1);
            let connection = PendingDb {
                hub: &hub,
                db: Some(hub.connect()),
            };
            let db = connection.db.as_ref().unwrap();
            for (x, f) in [&s, &other].into_iter().zip(&frozen) {
                assert!(x.lock().run.is_some());
                assert!(matches_rows(&disk(db, &x.id), f));
            }
            for (tx, gate) in held {
                assert!(gate.count() == 1 && gate.at() >= settled.at() + SHUTDOWN_WAIT);
                assert!(tx.send(()).is_ok());
            }
            for x in [&s, &other] {
                assert!(crate::engine::wait_idle(x, SESSION_STOP_WAIT).await);
            }
            drop(connection);
            retain.pending = false;
        });
        run_driven(4, |clock| async move {
            let (mut hub, _) = fixture(false).await;
            hub.owner.clock = clock;
            let mut retain = RetainOnLoss {
                busy: &hub.owner.busy,
                pending: true,
            };
            let returned = arm(&hub.store.path, "", FP::WorkerReturned);
            let empty = new_live(&hub).await;
            let forced = new_live(&hub).await;
            forced.lock().force_persist = true;
            let skipped = arm(&hub.store.path, &empty.id, FP::Skipped);
            let committed = arm(&hub.store.path, &forced.id, FP::Received);
            hub.shutdown.cancel();
            shutdown_all(&hub).await;
            assert!(returned.count() == 1);
            retain.pending = false;
            assert!(skipped.count() == 1 && committed.count() == 1);
            assert!(!hub.store.exists(&empty.id) && hub.store.exists(&forced.id));
        });
        let staged = drive_final(staged_drop).expect("staged driver");
        assert!(
            save && flush && staged,
            "second={save} flush={flush} staged={staged}"
        );
    }

    async fn check_goal_pair(
        hub: &Arc<Hub>,
        c: &Arc<Conn>,
        s: &Session,
        mid: &str,
        paths: &[String; 2],
    ) {
        let read = |path: &str| Request::GetGoalFile {
            session_id: s.id.clone(),
            message_id: mid.into(),
            call_id: "k".into(),
            path: path.into(),
        };
        let file = crate::api::handle(hub, c, read(&paths[0]))
            .await
            .unwrap_or_else(|_| panic!("bound file"));
        assert!(file["file"]["text"] == "first" && file["file"]["path"] == paths[0]);
        let other = crate::api::handle(hub, c, read(&paths[1])).await;
        assert!(matches!(other, Err(e) if e.code.is_none()
            && e.message == format!("Path is not a goal file of this tool call: {}", paths[1])));
    }

    // Unlike the LG fixtures, the retained tail here is a finished assistant.
    fn freeze_finished(st: &SessionState, sid: &str) -> Option<Frozen> {
        use ref_proto::{Message, Part, Role};
        if st.info.id != sid
            || st.window_start_seq != 0
            || st.history_barrier
            || st.dup_anchor.is_some()
            || st.handoff_queue.is_some()
            || st.run.is_some()
            || st.closed
            || st.info.closed_at.is_some()
        {
            return None;
        }
        let user = |m: &Message, expected: &str| {
            m.role == Role::User
                && m.source == MessageSource::Human
                && matches!(m.parts.as_slice(), [Part::Text { text, .. }] if text == expected)
        };
        let b = match st.messages.as_slice() {
            [keep, b] if user(keep, "keep") => b,
            [b] => b,
            _ => return None,
        };
        if b.role != Role::Assistant
            || b.source != MessageSource::Human
            || b.time_end.is_none()
            || st.queue.len() > 1
            || st.queue.front().is_some_and(|m| !user(m, "queued"))
        {
            return None;
        }
        let mut ids = std::collections::HashSet::new();
        for m in st.messages.iter().chain(&st.queue) {
            if !crate::store::valid_id(&m.id) || !ids.insert(&m.id) {
                return None;
            }
        }
        let mut info = st.info.clone();
        info.live = false;
        info.attached = 0;
        info.status = SessionStatus::Idle;
        info.busy_since = None;
        Some(Frozen {
            info,
            reported: st.reported,
            context_notice: st.context_notice,
            model_explicit: st.model_explicit,
            messages: st.messages.clone(),
            queue: st.queue.iter().cloned().collect(),
        })
    }

    // Return true only for a demonstrable bad commit. Keep recording the two
    // entry points independently, even on the pre-fix tree.
    async fn finished_save(
        text: bool,
        reopen: bool,
        truncate: bool,
        change: &str,
        checked: bool,
    ) -> bool {
        use ref_proto::{Part, Role, ServerFrame};
        use serde_json::json;
        let (hub, seed) = fixture(text).await;
        assert!(hub.store.reference_lease() == Ok(!text));
        let paths = [("a.md", "first"), ("b.md", "other")].map(|(name, body)| {
            let path = hub.opts.data_dir.join(name);
            assert!(fs::write(&path, body).is_ok());
            dunce::canonicalize(path)
                .unwrap_or_else(|_| panic!("private file"))
                .to_str()
                .expect("fixture path")
                .to_owned()
        });
        assert!(paths[0] != paths[1]);
        let part = match change {
            "goal" | "call" => serde_json::from_value(json!({
                "type":"tool", "call_id":"k", "name":"create_session", "input":{}, "raw_input":"{}",
                "state":"done", "output":"ok", "time":1, "time_end":2, "meta":{"goal_files":[paths[0]]}
            })).unwrap_or_else(|_| panic!("completed tool")),
            _ => Part::Text { text: "old".into(), time: 1 },
        };
        let mut answer =
            crate::session::new_message(Role::Assistant, MessageSource::Human, vec![part]);
        answer.time_end = Some(answer.time);
        let old = {
            let mut st = seed.lock();
            assert!(st.messages.len() == 1 && st.queue.is_empty() && !st.text_base.conflicted());
            st.messages.push(answer.clone());
            freeze_finished(&st, &seed.id).expect("seed fixture")
        };
        let original = json!(old.messages);
        persist(&hub, &seed);
        assert!(hub.store.flush().is_ok() && !seed.lock().text_base.conflicted());
        let mut retain = RetainOnLoss {
            busy: &hub.owner.busy,
            pending: false,
        };
        let pending = PendingDb {
            hub: &hub,
            db: Some(hub.connect()),
        };
        let db = pending.db.as_ref().expect("independent connection");
        let read = |sid: &str| -> Rows {
            let tx = db
                .unchecked_transaction()
                .unwrap_or_else(|_| panic!("read begin"));
            let rows = disk(&tx, sid);
            assert!(tx.commit().is_ok(), "read commit");
            rows
        };
        let seeded = read(&seed.id);
        assert!(matches_rows(&seeded, &old), "seed rows");
        let (s, before) = if reopen {
            close_history(&hub, &seed).await;
            let live = get_or_load(&hub, &seed.id)
                .await
                .unwrap_or_else(|_| panic!("reopen"));
            assert!(!Arc::ptr_eq(&live, &seed) && hub.store.flush().is_ok());
            let reopened = {
                let st = live.lock();
                assert!(
                    !st.text_base.conflicted()
                        && st.queue.is_empty()
                        && json!(st.messages) == original
                );
                freeze_finished(&st, &seed.id).expect("reopen fixture")
            };
            let rows = read(&seed.id);
            assert!(matches_rows(&rows, &reopened), "reopen rows");
            (live, rows)
        } else {
            (seed.clone(), seeded)
        };
        let conn = hub.add_conn();
        {
            let mut c = conn.lock();
            c.hello = true;
            assert!(!c.readonly && c.watch.insert(s.id.clone()));
        }
        let connected = || !conn.kill.is_cancelled() && !conn.out.overflow.load(SeqCst);
        if change == "goal" {
            check_goal_pair(&hub, &conn, &s, &answer.id, &paths).await;
        }
        let control = change == "same";
        let (base, mut want) = {
            let mut st = s.lock();
            assert!(
                registered(&hub, &s)
                    && !st.closed
                    && !st.text_base.conflicted()
                    && st.info.closed_at.is_none()
            );
            assert!(
                st.window_start_seq == 0
                    && st.run.is_none()
                    && st.queue.is_empty()
                    && st.handoff_queue.is_none()
            );
            assert!(json!(st.messages) == original);
            if truncate {
                st.messages.remove(0);
            }
            let b = st.messages.last_mut().expect("retained");
            assert!(b.id == answer.id && b.parts.len() == 1 && json!(b) == json!(answer));
            match change {
                "same" => {}
                "text" => {
                    b.parts[0] = Part::Text {
                        text: "new".into(),
                        time: 1,
                    }
                }
                "append" => b.parts.push(
                    serde_json::from_value(json!({
                        "type":"tool", "call_id":"c9", "name":"bash", "input":{}, "raw_input":"{}",
                        "state":"running"
                    }))
                    .unwrap_or_else(|_| panic!("new tool")),
                ),
                "call" => {
                    let Part::Tool { call_id, .. } = &mut b.parts[0] else {
                        panic!("call")
                    };
                    *call_id = "j".into();
                }
                "goal" => {
                    let Part::Tool {
                        meta: Some(meta), ..
                    } = &mut b.parts[0]
                    else {
                        panic!("meta")
                    };
                    meta["goal_files"][0] = json!(paths[1]);
                }
                _ => unreachable!(),
            }
            assert!(b.id == answer.id && (json!(b) == json!(answer)) == control);
            if control && !checked {
                st.queue
                    .push_back(user_message(MessageSource::Human, "queued".into(), vec![]));
            }
            assert!(st.persisted_locked().is_some());
            let want = freeze_finished(&st, &s.id).expect("target fixture");
            assert!(want.messages.len() == 2 - usize::from(truncate));
            assert!(
                want.queue.len() == usize::from(control && !checked)
                    && want
                        .queue
                        .iter()
                        .all(|q| old.messages.iter().all(|m| m.id != q.id))
            );
            (st.text_base.clone(), want)
        };
        let draft = json!(want.messages);
        let gate = |point| arm(&hub.store.path, &s.id, point);
        let ordinary = gate(FP::LiveStart);
        let queued = gate(FP::CheckedQueued);
        let close = gate(FP::CheckedStart);
        let answered = gate(FP::Answered);
        let staged = gate(FP::Staged);
        let committed = gate(FP::Committed);
        let check = gate(FP::BeforeCheck);
        let answering = gate(FP::BeforeAnswer);
        let exit = gate(FP::WatchExit);
        assert!(connected() && !base.conflicted());
        if !checked {
            persist(&hub, &s);
            assert!(
                hub.store.flush().is_ok() && ordinary.count() == 1,
                "ordinary dispatch"
            );
            assert!(
                queued.count() == 0
                    && close.count() == 0
                    && answered.count() == 0
                    && check.count() == 0
                    && answering.count() == 0,
                "ordinary isolation"
            );
            let saved_count = usize::from(!base.conflicted());
            assert!(
                staged.count() == saved_count && committed.count() == saved_count,
                "ordinary save"
            );
            if control {
                let saved = read(&s.id);
                assert!(
                    !base.conflicted() && saved != before && matches_rows(&saved, &want),
                    "queued rows"
                );
            }
        }
        let invoke_close = checked || control;
        let success = if invoke_close {
            let prior = usize::from(!checked);
            assert!(
                ordinary.count() == prior && staged.count() == prior && committed.count() == prior
            );
            {
                let st = s.lock();
                assert!(
                    registered(&hub, &s) && Arc::ptr_eq(&st.text_base, &base) && !base.conflicted()
                );
                assert!(
                    !st.closed && st.info.closed_at.is_none() && memory_matches(&st, &want, false)
                );
            }
            assert!(connected() && conn.lock().watch.contains(&s.id));
            let req = Request::Close {
                session_id: s.id.clone(),
            };
            retain.pending = true;
            let t0 = Instant::now();
            let d = t0 + SESSION_STOP_WAIT / 2;
            let result = crate::api::handle(&hub, &conn, req).await;
            let t1 = Instant::now();
            assert!(t0 <= t1 && t1 < d, "close return");
            assert!(answered.seen_before(1, d).await, "close answer");
            assert!(
                final_probe::fence(&hub.store, &s.id, d) == Ok(true),
                "close fence"
            );
            let n = answered.count();
            assert!(
                queued.count() == 1 && close.count() == 1 && n == 1,
                "close dispatch"
            );
            let sent = queued.at();
            let start = close.at();
            let answer = Some(answered.at());
            // The queue probe follows send; the answer probe can even trail the caller.
            let timely = |ret: Instant, n: usize, answer: Option<Instant>| -> bool {
                t0 <= ret
                    && ret < d
                    && n == 1
                    && t0 <= sent
                    && sent <= ret
                    && t0 <= start
                    && start <= ret
                    && answer.is_some_and(|at| start <= at && at < d)
            };
            assert!(timely(t1, n, answer), "close interval");
            retain.pending = false;
            assert!(!timely(d, n, answer) && !timely(t1, n, Some(d)));
            assert!(!timely(t1, n, None) && !timely(t1, 2, answer));
            assert!(timely(t1, n, Some(t1 + Duration::from_nanos(1))));
            let accepted = usize::from(result.is_ok());
            assert!(
                staged.count() == prior + accepted
                    && committed.count() == prior + accepted
                    && check.count() == accepted
                    && answering.count() == accepted,
                "checked save"
            );
            match result {
                Ok(_) => true,
                Err(e) => {
                    assert!(e.message == SAVE_CONFLICT && e.code.is_none());
                    false
                }
            }
        } else {
            !base.conflicted()
        };
        assert!(ordinary.count() == usize::from(!checked));
        if success {
            assert!(!base.conflicted());
            if invoke_close {
                assert!(hub.session(&s.id).is_none());
            } else {
                assert!(registered(&hub, &s));
            }
            {
                let st = s.lock();
                assert!(Arc::ptr_eq(&st.text_base, &base) && st.closed == invoke_close);
                assert!(st.info.closed_at.is_some() == invoke_close);
                if invoke_close {
                    want.info.closed_at = st.info.closed_at;
                }
            }
            let after = read(&s.id);
            assert!(
                after != before && matches_rows(&after, &want),
                "committed rows"
            );
        } else {
            assert!(!control && staged.count() == 0 && base.conflicted());
            assert!(
                registered(&hub, &s) && read(&s.id) == before,
                "rejected rows"
            );
            exit.wait().await;
            assert!(exit.count() == 1);
            let st = s.lock();
            assert!(!st.closed && st.info.closed_at.is_none() && Arc::ptr_eq(&st.text_base, &base));
            assert!(
                memory_matches(&st, &want, false)
                    && st.window_start_seq == 0
                    && json!(st.messages) == draft
            );
        }
        let frames = conn.out.drain();
        assert!(connected());
        assert_eq!(
            frames
                .iter()
                .filter(|f| matches!(f, ServerFrame::Event {
            session_id, event: SessionEvent::Closed } if session_id == &s.id))
                .count(),
            usize::from(success && invoke_close)
        );
        let mut errors = frames.iter().filter_map(|f| match f {
            ServerFrame::Event {
                session_id,
                event: SessionEvent::Error { text },
            } if session_id == &s.id => Some(text.as_str()),
            _ => None,
        });
        assert!(errors.next() == (!success).then_some(SAVE_CONFLICT) && errors.next().is_none());
        if !success {
            assert!(
                !frames
                    .iter()
                    .any(|f| matches!(f, ServerFrame::HistoryChanged {
                change: Some(HistoryChange::Upserted { session }), .. } if session.id == s.id))
            );
            let copy = crate::api::handle(&hub, &conn, attach_req(&s, true))
                .await
                .unwrap_or_else(|_| panic!("copy draft"));
            assert!(connected() && copy["snapshot"]["messages"] == draft);
            assert!(
                hub.store.flush().is_ok() && read(&s.id) == before,
                "copied rows"
            );
            if change == "goal" {
                // Only after proving failure and copyability, isolate the artificial
                // live edit. The host removal is NOT a successful Close.
                hub.remove_conn(conn.id);
                assert!(
                    hub.remove_session(&s.id)
                        .is_some_and(|old| Arc::ptr_eq(&old, &s))
                );
                let reader = get_or_load(&hub, &s.id)
                    .await
                    .unwrap_or_else(|_| panic!("isolated reader"));
                assert!(!Arc::ptr_eq(&reader, &s) && json!(reader.lock().messages) == original);
                let fresh = hub.add_conn();
                fresh.lock().hello = true;
                check_goal_pair(&hub, &fresh, &reader, &answer.id, &paths).await;
                hub.remove_conn(fresh.id);
                assert!(
                    hub.store.flush().is_ok() && read(&s.id) == before,
                    "isolated rows"
                );
            }
        }
        if !conn.kill.is_cancelled() {
            hub.remove_conn(conn.id);
        }
        success && !control
    }

    #[tokio::test]
    async fn live_finished_rows_are_not_editable() {
        let mut accepted = [0usize; 2];
        for text in [false, true] {
            for reopen in [false, true] {
                for truncate in [false, true] {
                    for change in ["same", "text", "call", "goal", "append"] {
                        for checked in [false, true] {
                            if finished_save(text, reopen, truncate, change, checked).await {
                                accepted[usize::from(checked)] += 1;
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(accepted, [0, 0], "bad ordinary and checked commits");
    }

    async fn close_boundary(text: bool, delete: bool, cut: &str) {
        use ref_proto::ServerFrame;
        let (hub, s) = fixture(text).await;
        let path = &hub.store.path;
        let conn = hub.add_conn();
        conn.lock().hello = true;
        conn.lock().watch.insert(s.id.clone());
        let exit = arm(path, &s.id, FP::WatchExit);
        let old = {
            let mut st = s.lock();
            st.info.closed_at = Some(7);
            stimulus(&st, &s.id, &["keep"], &[]).expect("old close fixture")
        };
        persist(&hub, &s);
        assert!(
            hub.store
                .reference_lease()
                .is_ok_and(|shared| shared != text)
        );
        let connection = PendingDb {
            hub: &hub,
            db: Some(hub.connect()),
        };
        let db = connection.db.as_ref().unwrap();
        let before = disk(db, &s.id);
        assert!(matches_rows(&before, &old));
        let base = s.lock().text_base.clone();
        let deleted = arm(path, &s.id, FP::Delete);
        let queued = arm(path, &s.id, FP::CheckedQueued);
        let answered = arm(path, &s.id, FP::Answered);
        let aborted = arm(path, &s.id, FP::Aborted);
        let failed_live = matches!(cut, "pending" | "failed");
        if failed_live || cut == "success" {
            db.execute_batch(
                "CREATE TRIGGER refuse BEFORE UPDATE OF title ON sessions
                WHEN NEW.title='A' BEGIN SELECT RAISE(ABORT,'probe-abort'); END",
            )
            .unwrap();
        } else if cut == "checked" {
            db.execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON messages
                BEGIN SELECT RAISE(ABORT,'probe-abort'); END",
            )
            .unwrap();
        }
        let live = (cut == "pending").then(|| pause(path, &s.id, FP::LiveStart));
        if failed_live {
            s.lock().info.title = "A".into();
            persist(&hub, &s);
            if let Some(gate) = &live {
                gate.wait().await;
                assert!(!base.conflicted());
            } else {
                assert!(hub.store.flush().is_ok() && base.conflicted());
            }
        }
        let (draft, mut frozen) = {
            let mut st = s.lock();
            st.info.title = "B".into();
            st.messages.push(user_message(
                MessageSource::Human,
                "copy this".into(),
                vec![],
            ));
            for body in ["queued one", "queued two"] {
                st.queue
                    .push_back(user_message(MessageSource::Human, body.into(), vec![]));
            }
            let f = stimulus(
                &st,
                &s.id,
                &["keep", "copy this"],
                &["queued one", "queued two"],
            )
            .expect("close fixture");
            (serde_json::json!([st.messages, st.queue]), f)
        };
        let request = if delete {
            Request::Delete {
                session_id: s.id.clone(),
            }
        } else {
            Request::Close {
                session_id: s.id.clone(),
            }
        };
        let mut work = Box::pin(crate::api::handle(&hub, &conn, request));
        let success = cut == "success";
        let mut committed = None;
        if let Some(gate) = &live {
            assert!(!delete); // Delete first goes through check_delete on the DB FIFO.
            assert!(futures_util::poll!(&mut work).is_pending());
            assert!(s.lock().closed && queued.count() == 1 && !base.conflicted());
            gate.release();
            assert!(work.await.is_err() && aborted.count() == 1);
        } else if matches!(cut, "failed" | "checked") {
            assert!(work.await.is_err() && aborted.count() == 1);
        } else {
            let point = match cut {
                "stage" => FP::Staged,
                "commit" => FP::Committed,
                "answer" | "success" => FP::BeforeAnswer,
                _ => unreachable!(),
            };
            let gate = pause(path, &s.id, point);
            tokio::select! {
                _ = gate.wait() => {}
                _ = &mut work => panic!("early close"),
            }
            {
                let st = s.lock();
                assert!(st.closed && registered(&hub, &s) && !base.conflicted());
                assert!(
                    Arc::ptr_eq(&base, &st.text_base)
                        && answered.count() == 0
                        && deleted.count() == 0
                );
                let closed = st
                    .info
                    .closed_at
                    .filter(|&t| t > 7)
                    .expect("temporary close");
                frozen.info.closed_at = Some(closed);
            }
            let rows = disk(db, &s.id);
            if cut == "stage" {
                assert!(rows == before && matches_rows(&rows, &old));
            } else {
                assert!(rows != before && matches_rows(&rows, &frozen));
                if success {
                    reject_edits(&rows, &frozen);
                }
                committed = Some(rows);
            }
            if success {
                gate.release();
                assert!(work.await.is_ok());
            } else {
                drop(work);
                let st = s.lock();
                assert!(base.conflicted() && !st.closed && st.info.closed_at == Some(7));
                gate.release();
            }
        }
        assert!(hub.store.flush().is_ok());
        assert_eq!(queued.count(), usize::from(cut != "failed"));
        assert_eq!(answered.count(), queued.count());
        assert_eq!(deleted.count(), usize::from(delete && success));
        let after = disk(db, &s.id);
        if success && delete {
            assert!(committed.is_some() && after.is_empty());
        } else if let Some(raw) = committed {
            assert!(after == raw && matches_rows(&after, &frozen));
        } else {
            assert!(!success && after == before && matches_rows(&after, &old));
        }
        if success {
            assert!(!registered(&hub, &s) && !conn.lock().watch.contains(&s.id));
            assert!(!base.conflicted());
        } else {
            exit.wait().await;
            assert!(registered(&hub, &s) && conn.lock().watch.contains(&s.id));
            let st = s.lock();
            assert!(Arc::ptr_eq(&base, &st.text_base) && base.conflicted() && !st.closed);
            assert!(
                st.info.closed_at == Some(7) && draft == serde_json::json!([st.messages, st.queue])
            );
        }
        let frames = conn.out.drain();
        assert_eq!(
            frames
                .iter()
                .filter(|f| matches!(
                    f,
                    ServerFrame::Event {
                        event: SessionEvent::Closed,
                        ..
                    }
                ))
                .count(),
            usize::from(success)
        );
        assert_eq!(
            frames
                .iter()
                .filter(|f| matches!(
                    f,
                    ServerFrame::HistoryChanged {
                        change: Some(HistoryChange::Deleted { .. }),
                        ..
                    }
                ))
                .count(),
            usize::from(success && delete)
        );
        if !success {
            assert!(frames.iter().any(|f| matches!(f, ServerFrame::Event {
                event: SessionEvent::Error { text }, .. } if text == SAVE_CONFLICT)));
            let page = crate::api::handle(&hub, &conn, attach_req(&s, true)).await;
            assert!(page.is_ok_and(|v| v.to_string().contains("copy this")));
            assert!(
                conn.out
                    .drain()
                    .iter()
                    .any(|f| matches!(f, ServerFrame::Toast { text, .. } if text == SAVE_CONFLICT))
            );
            let req = Request::Delete {
                session_id: s.id.clone(),
            };
            assert!(crate::api::handle(&hub, &conn, req).await.is_err());
            assert!(registered(&hub, &s) && deleted.count() == 0);
            hub.remove_session(&s.id); // teardown only, never a success witness
        }
        let weak = Arc::downgrade(&s);
        drop(base);
        drop(s);
        assert!(weak.upgrade().is_none());
        if success {
            exit.wait().await;
        }
        assert_eq!(exit.count(), 1);
        drop(connection);
    }

    async fn close_matrix(text: bool) {
        for delete in [false, true] {
            for cut in ["checked", "stage", "commit", "answer", "success"] {
                close_boundary(text, delete, cut).await;
            }
        }
        for cut in ["failed", "pending"] {
            close_boundary(text, false, cut).await;
        }
    }

    #[tokio::test]
    async fn shared_close_conflict_keeps_draft() {
        use ref_proto::ServerFrame;
        close_matrix(false).await;
        for case in ["failed", "pending", "close", "delete", "cancel", "success"] {
            let (hub, s) = fixture(false).await;
            let conn = hub.add_conn();
            conn.lock().hello = true;
            conn.lock().watch.insert(s.id.clone());
            persist(&hub, &s);
            assert!(hub.store.reference_lease().unwrap() && hub.store.exists(&s.id));
            let db = hub.connect();
            let base = s.lock().text_base.clone();
            let queued = user_message(MessageSource::Human, "queued".into(), vec![]);
            {
                let mut st = s.lock();
                st.queue.push_back(queued.clone());
                st.messages.push(user_message(
                    MessageSource::Human,
                    "copy this".into(),
                    vec![],
                ));
            }
            let close = Request::Close {
                session_id: s.id.clone(),
            };
            if case == "success" {
                assert!(crate::api::handle(&hub, &conn, close).await.is_ok());
                assert!(!registered(&hub, &s));
                assert_eq!(
                    conn.out
                        .drain()
                        .iter()
                        .filter(|f| matches!(
                            f,
                            ServerFrame::Event {
                                event: SessionEvent::Closed,
                                ..
                            }
                        ))
                        .count(),
                    1
                );
                hub.close_db(db);
                continue;
            }
            db.execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT,'stop'); END").unwrap();
            if case == "cancel" {
                db.execute_batch("BEGIN IMMEDIATE").unwrap();
                let leaving = hub.add_conn();
                leaving.lock().fg.insert(s.id.clone());
                s.lock().info.attached = 1;
                {
                    let edit = hub.update.session_edit().unwrap_or_else(|_| panic!("edit"));
                    let mut work = std::pin::pin!(close_in_edit(&hub, &s, &edit));
                    assert!(futures_util::poll!(&mut work).is_pending() && s.lock().closed);
                    hub.remove_conn(leaving.id);
                    assert_eq!(s.info().attached, 0);
                }
                db.execute_batch("ROLLBACK").unwrap();
            } else {
                if matches!(case, "failed" | "pending") {
                    persist(&hub, &s);
                    if case == "failed" {
                        assert!(hub.store.exists(&s.id) && base.conflicted());
                    }
                }
                let req = if case == "delete" {
                    Request::Delete {
                        session_id: s.id.clone(),
                    }
                } else {
                    close
                };
                assert!(crate::api::handle(&hub, &conn, req).await.is_err());
            }
            assert!(registered(&hub, &s) && base.conflicted());
            assert!(conn.lock().watch.contains(&s.id));
            {
                let st = s.lock();
                assert!(
                    Arc::ptr_eq(&base, &st.text_base) && !st.closed && st.info.closed_at.is_none()
                );
                assert!(
                    st.messages[1].raw_text() == "copy this"
                        && st.queue.front().is_some_and(|m| m.id == queued.id)
                );
            }
            assert!(hub.store.exists(&s.id));
            let count: i64 = db
                .query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1);
            tokio::time::timeout(SESSION_STOP_WAIT, async {
                loop {
                    let frames = conn.out.drain();
                    assert!(!frames.iter().any(|f| matches!(
                        f,
                        ServerFrame::Event {
                            event: SessionEvent::Closed,
                            ..
                        }
                    )));
                    if frames.iter().any(|f| {
                        matches!(f, ServerFrame::Event {
                        event: SessionEvent::Error { text }, .. } if text == SAVE_CONFLICT)
                    }) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let request = Request::Attach {
                session_id: s.id.clone(),
                foreground: true,
                limit: None,
                goal: None,
            };
            assert!(
                matches!(crate::api::handle(&hub, &conn, request).await, Ok(v) if v.to_string().contains("copy this"))
            );
            assert!(
                conn.out
                    .drain()
                    .iter()
                    .any(|f| matches!(f, ServerFrame::Toast { text, .. } if text == SAVE_CONFLICT))
            );
            let weak = Arc::downgrade(&s);
            hub.remove_session(&s.id);
            drop(s);
            assert!(weak.upgrade().is_none());
            hub.close_db(db);
        }
    }

    #[tokio::test]
    async fn text_conflict_keeps_live_draft() {
        use ref_proto::ServerFrame;
        close_matrix(true).await;
        for cancel in [false, true] {
            let (hub, s) = fixture(true).await;
            let conn = hub.add_conn();
            conn.lock().hello = true;
            conn.lock().watch.insert(s.id.clone());
            persist(&hub, &s);
            assert!(matches!(hub.store.reference_lease(), Ok(false)));
            assert!(hub.store.exists(&s.id));
            s.lock().messages.push(user_message(
                MessageSource::Human,
                "copy this".into(),
                vec![],
            ));
            let edit = hub.update.session_edit().unwrap_or_else(|_| panic!("edit"));
            if cancel {
                let db = hub.connect();
                assert!(db.execute_batch("BEGIN IMMEDIATE").is_ok());
                {
                    let mut close = std::pin::pin!(close_in_edit(&hub, &s, &edit));
                    assert!(futures_util::poll!(&mut close).is_pending());
                    assert!(s.lock().closed);
                }
                assert!(db.execute_batch("ROLLBACK").is_ok());
                hub.close_db(db);
            } else {
                assert!(hub.store.delete(&s.id).is_ok());
                assert!(close_in_edit(&hub, &s, &edit).await.is_err());
                assert!(!hub.store.exists(&s.id));
            }
            drop(edit);
            assert!(registered(&hub, &s) && !s.lock().closed);
            assert!(s.info().closed_at.is_none() && s.lock().text_base.conflicted());
            assert!(!persist_locked(&hub, &s, &s.lock(), true));
            let notice = async {
                loop {
                    for frame in conn.out.drain() {
                        if let ServerFrame::Event { event, .. } = frame {
                            assert!(!matches!(event, SessionEvent::Closed));
                            if matches!(event, SessionEvent::Error { text } if text == SAVE_CONFLICT)
                            {
                                return;
                            }
                        }
                    }
                    tokio::task::yield_now().await;
                }
            };
            assert!(
                tokio::time::timeout(SESSION_STOP_WAIT, notice)
                    .await
                    .is_ok()
            );
            let attach = Request::Attach {
                session_id: s.id.clone(),
                foreground: true,
                limit: None,
                goal: None,
            };
            let result = crate::api::handle(&hub, &conn, attach).await;
            assert!(matches!(result, Ok(page) if page.to_string().contains("copy this")));
            assert!(conn.out.drain().iter().any(|f| matches!(
                f, ServerFrame::Toast { text, .. } if text == SAVE_CONFLICT
            )));
            let weak = Arc::downgrade(&s);
            hub.remove_session(&s.id);
            drop(s);
            assert!(weak.upgrade().is_none());
        }
    }

    #[test]
    fn resolve_model_without_configured_default_allows_empty_session() {
        let cfg = Config::default();
        let model = resolve_model(&cfg, ref_config::DEFAULT_AGENT, None).unwrap();
        assert_eq!(model, ModelRef::default());
    }
}
