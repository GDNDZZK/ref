//! Session-level operations shared by the request API and the peer tools:
//! create / load / close / persist.

use crate::api::ApiError;
use crate::hub::{CloseBatch, Conn, Hub, SidIntent, SidLease};
use crate::session::{Session, SessionState, cancel_unfinished};
use crate::store::{SaveResult, SaveWait, StashColumn, TextBase};
use crate::update::SessionEdit;
use ref_config::Config;
use ref_proto::{
    HistoryChange, Message, ModelRef, SessionEvent, SessionGoal, SessionInfo, SessionStatus,
};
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
        p.wait_config().await;
        check_attach(hub, attach)?;
    }
    let kill = attach.map(|c| c.kill.clone());
    let hub = hub.clone();
    let cwd = cwd.to_owned();
    tokio::task::spawn_blocking(move || {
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
    update_held_except(hub, s, st, None)
}

fn update_held_except(
    hub: &Hub,
    s: &Session,
    st: &SessionState,
    allowed_handoff: Option<&Arc<[Message]>>,
) -> bool {
    if hub.update.deferred_update_tool_for(&s.id).is_some() {
        return true;
    }
    match (&st.handoff_queue, allowed_handoff) {
        (None, _) => false,
        (Some(cur), Some(allowed)) => !Arc::ptr_eq(cur, allowed),
        (Some(_), None) => true,
    }
}

pub(crate) struct StashClose {
    pub(crate) resume_json: String,
    pub(crate) held_queue: Option<Arc<[Message]>>,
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
    let (hub, session, base) = (
        Arc::downgrade(hub),
        Arc::downgrade(s),
        Arc::downgrade(&base),
    );
    tokio::spawn(async move {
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
        .save_checked(snapshot, st.text_base.clone(), StashColumn::Keep)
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
            if st.info.attached != self.attached
                && let Some(hub) = self.hub.upgrade()
                && registered(&hub, &self.session)
            {
                hub.emit_info_only(&st);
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
    allowed_handoff: Option<&Arc<[Message]>>,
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
    if update_held_except(hub, s, st, allowed_handoff) {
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
    close_in_batch(hub, s, edit, None, None).await
}

pub(crate) async fn close_in_batch<'a>(
    hub: &'a Arc<Hub>,
    s: &Arc<Session>,
    edit: &SessionEdit,
    batch: Option<&mut CloseBatch<'a>>,
    stash: Option<StashClose>,
) -> Result<(), String> {
    let owner = Arc::new(hub.begin_sid(&s.id, SidIntent::Close)?);
    close_inner(hub, s, edit, &owner, false, batch, stash).await
}

pub(crate) async fn close_peer_in_edit(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    edit: &SessionEdit,
) -> Result<(), String> {
    let owner = Arc::new(hub.begin_sid(&s.id, SidIntent::Close)?);
    #[cfg(test)]
    crate::hub::tests::pause_at("peer-close-reserved");
    close_inner(hub, s, edit, &owner, true, None, None).await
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
    close_inner(hub, s, edit, owner, false, None, None).await
}

async fn close_inner<'a>(
    hub: &'a Arc<Hub>,
    s: &Arc<Session>,
    _edit: &SessionEdit,
    owner: &Arc<SidLease>,
    peer: bool,
    batch: Option<&mut CloseBatch<'a>>,
    stash: Option<StashClose>,
) -> Result<(), String> {
    let (stash_col, held_queue) = match stash {
        Some(s) => (StashColumn::Set(s.resume_json), s.held_queue),
        None => (StashColumn::Keep, None),
    };
    {
        let mut st = s.lock();
        can_close(hub, s, &st, owner, peer, held_queue.as_ref())?;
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
        can_close(hub, s, &st, owner, peer, held_queue.as_ref())?;
        if st.run.is_some() {
            return Err("Session restarted. Please retry close.".into());
        }
        let saved_handoff = if held_queue.is_some() {
            st.handoff_queue.take()
        } else {
            None
        };
        let snapshot = st.persisted_locked();
        if saved_handoff.is_some() {
            st.handoff_queue = saved_handoff;
        }
        let Some(mut snapshot) = snapshot else {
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
        let queued = hub.store.save_checked(snapshot, base.clone(), stash_col);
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
    let wait = queued?;
    let receipt = tokio::task::spawn_blocking(move || {
        wait.wait(deadline.saturating_duration_since(tokio::time::Instant::now()))
    });
    match tokio::time::timeout_at(deadline, receipt).await {
        Ok(Ok(Ok(_))) => {}
        Ok(Ok(Err(e))) => return Err(e),
        Ok(Err(_)) => return Err("Session save task failed; please retry.".into()),
        Err(_) => return Err("Timed out waiting for session save; please retry.".into()),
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
        if draft.base.conflicted() {
            return Err(SAVE_CONFLICT.into());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("Timed out waiting for session close; please retry.".into());
        }
        finish_close_owned(
            hub,
            s,
            &mut st,
            owner,
            closed_info.closed_at.ok_or(SESSION_GONE)?,
            batch,
        )?;
        if let Some(held) = &held_queue
            && st
                .handoff_queue
                .as_ref()
                .is_some_and(|cur| Arc::ptr_eq(cur, held))
        {
            st.handoff_queue = None;
        }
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
            tracing::warn!("session save not confirmed on shutdown");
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
                _ => unconfirmed += 1,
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
    for (slot, wait) in pending {
        if slot.state.get().is_some() {
            return false;
        }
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
    let remaining = deadline.saturating_duration_since(Instant::now());
    !remaining.is_zero()
        && matches!(rx.recv_timeout(remaining), Ok(Ok(())))
        && Instant::now() < deadline
}

/// Graceful shutdown is best effort, not evidence that any particular draft is durable.
pub async fn shutdown_all(hub: &Arc<Hub>) {
    let deadline = tokio::time::Instant::now() + SHUTDOWN_TIMEOUT;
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
            let _ = timeout_at(stop, crate::engine::wait_idle(&s, stop - now)).await;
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
    let worker =
        tokio::task::spawn_blocking(move || wait_final(pending, flush, deadline.into_std()));
    if expired() {
        return;
    }
    let barrier = matches!(worker.await, Ok(true)) && !expired();
    guard.settle();
    if !barrier {
        tracing::warn!("session store barrier not confirmed on shutdown");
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
    use crate::hub::tests::load_refs;
    use crate::session::user_message;
    use crate::store::Store;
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
        config_gate: tokio::sync::Mutex<()>,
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
                config_gate: tokio::sync::Mutex::new(()),
                tx,
                rx: std::sync::Mutex::new(Some(rx)),
            })
        }

        pub(crate) fn install(hub: &Hub, hold: Option<Point>) -> Arc<Self> {
            let p = Self::new(hold);
            assert!(hub.w3_probe.set(p.clone()).is_ok());
            p
        }

        pub(crate) async fn lock_config(&self) -> tokio::sync::MutexGuard<'_, ()> {
            self.config_gate.lock().await
        }

        pub(crate) async fn wait_config(&self) {
            self.hit(Point::ConfigWait);
            let _ = self.config_gate.lock().await;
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

    struct OwnedLeaf {
        path: PathBuf,
        store: Option<Store>,
        shutdown: Option<tokio_util::sync::CancellationToken>,
        busy: AtomicBool,
        tasks: Arc<AtomicUsize>,
        clock: Arc<CleanupClock>,
        spent: bool,
    }

    impl OwnedLeaf {
        fn new(family: Family) -> Self {
            let root = scratch_dir();
            fs::create_dir_all(&root).expect("fixture scratch dir");
            let path = root.join(family.name(&crate::util::random_hex(32)));
            fs::create_dir(&path).expect("fixture dir");
            Self {
                path,
                store: None,
                shutdown: None,
                busy: AtomicBool::new(false),
                tasks: Arc::new(AtomicUsize::new(0)),
                clock: Arc::new(CleanupClock::default()),
                spent: false,
            }
        }

        fn in_use(&self) -> bool {
            self.busy.load(SeqCst) || self.tasks.load(SeqCst) != 0
        }

        fn finish(&mut self, d: Instant) -> Result<(), &'static str> {
            if std::mem::replace(&mut self.spent, true) {
                return Err("busy");
            }
            if let Some(stop) = self.shutdown.take() {
                stop.cancel();
            }
            if self.in_use() {
                return Err("busy");
            }
            if let Some(store) = self.store.take() {
                if Instant::now() >= d {
                    return Err("deadline");
                }
                store.close().map_err(|_| "ack")?;
            }
            fs::remove_dir_all(&self.path).map_err(|_| "remove")?;
            Ok(())
        }
    }

    impl Drop for OwnedLeaf {
        fn drop(&mut self) {
            if self.spent {
                return;
            }
            if let Err(fault) = self.finish(self.clock.deadline()) {
                if !std::thread::panicking() {
                    panic!("fixture cleanup: {fault}");
                }
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "fixture cleanup: {fault}");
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
        let inner = Hub::new(opts);
        owner.store = Some(inner.store.clone());
        owner.shutdown = Some(inner.shutdown.clone());
        FixtureHub { inner, owner }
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
        fixture_with(text_only, Arc::new(|_| Config::default())).await
    }

    pub(crate) async fn fixture_with(
        text_only: bool,
        loader: crate::hub::ConfigLoader,
    ) -> (FixtureHub, Arc<Session>) {
        let owner = OwnedLeaf::new(Family::Ops);
        let dir = owner.path.clone();
        if text_only {
            fs::write(dir.join("attachments"), b"unavailable").expect("fixture unavailable depot");
        }
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        opts.config_loader = loader;
        let hub = open_fixture(owner, opts);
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
        use ref_config::{Action, AgentConfig, ModelConfig, PermissionRules, ProviderConfig};
        use serde_json::json;
        let owner = OwnedLeaf::new(Family::Reload);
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
        new_live(&hub).await;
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
            let guard = self.probe.lock_config().await;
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
        let (hub, old) = fixture(text_only).await;
        if !empty {
            old.lock()
                .messages
                .push(user_message(MessageSource::Human, "suffix".into(), vec![]));
        }
        close_history(&hub, &old).await;
        let mut pending = PendingDb {
            hub: &hub,
            db: Some(hub.connect()),
        };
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

    async fn try_attach_socket(
        hub: &Arc<Hub>,
        conn: &Arc<crate::hub::Conn>,
        id: u64,
        req: Request,
    ) -> Result<(), crate::api::ApiError> {
        let permits = crate::api::acquire_attach(hub, conn)?;
        let _guard = match &req {
            Request::Attach { session_id, .. } => {
                Some(crate::api::register_pending_attach(conn, session_id, id))
            }
            _ => None,
        };
        crate::api::attach_socket(hub, conn, id, req, permits).await
    }

    async fn worker_cut(cancel: bool) {
        use crate::hub::{CONNECTION_ATTACHES, GLOBAL_ATTACHES};
        let (hub, x, _) = history().await;
        let starts = hub.mcp.counts()[1];
        let c = hub.add_conn();
        let p = Probe::install(&hub, Some(Point::ConfigWork));
        let release = Release(p.clone());
        assert_eq!(
            load_state(&hub, &x, &c).await,
            (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES)
        );
        let mut work = Box::pin(try_attach_socket(&hub, &c, 1, attach_req(&x, true)));
        p.drive(&mut work, Point::ConfigWork, 1).await;
        let during = load_state(&hub, &x, &c).await;
        let free_before = hub.config_files_lock.try_lock().is_ok();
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
        let free_after = hub.config_files_lock.try_lock().is_ok();
        let cwd = x.info().cwd;
        // Concurrent config reads do not serialize on `config_files_lock`.
        assert!(
            tokio::time::timeout(SESSION_STOP_WAIT, load_config(&hub, &cwd))
                .await
                .is_ok_and(|r| r.is_ok())
        );
        assert_eq!(p.count(Point::ConfigWait), 2);
        assert_eq!(p.count(Point::ConfigWork), 2);
        drop(release);
        if let Some(work) = pending {
            assert!(
                tokio::time::timeout(SESSION_STOP_WAIT, work)
                    .await
                    .is_ok_and(|r| r.is_err())
            );
        }
        p.reached(Point::WorkerDone, 3).await;
        assert!(
            tokio::time::timeout(SESSION_STOP_WAIT, hub.config_files_lock.lock())
                .await
                .is_ok()
        );
        assert_eq!(
            during,
            (false, Some(1), CONNECTION_ATTACHES - 1, GLOBAL_ATTACHES - 1)
        );
        assert_eq!(after, (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES));
        assert!(settled && free_before && free_after);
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
            use crate::hub::{CONNECTION_ATTACHES, GLOBAL_ATTACHES};
            assert_eq!(
                load_state(&hub, &x, &c).await,
                (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES)
            );
            let guard = p.lock_config().await;
            let mut work = Box::pin(try_attach_socket(&hub, &c, 1, attach_req(&x, true)));
            p.drive(&mut work, Point::ConfigWait, 1).await;
            assert_eq!(
                load_state(&hub, &x, &c).await,
                (false, Some(1), CONNECTION_ATTACHES - 1, GLOBAL_ATTACHES - 1)
            );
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
                assert!(hub.config_files_lock.try_lock().is_ok());
                assert_eq!(
                    load_state(&hub, &x, &c).await,
                    (false, Some(1), CONNECTION_ATTACHES - 1, GLOBAL_ATTACHES - 1)
                );
                c.kill.cancel();
                let status = futures_util::poll!(&mut work);
                let after = load_state(&hub, &x, &c).await;
                assert!(hub.config_files_lock.try_lock().is_ok());
                assert!(matches!(status, std::task::Poll::Ready(Err(e)) if e.message == "Connection closed."));
                assert_eq!(after, (true, None, CONNECTION_ATTACHES, GLOBAL_ATTACHES));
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
            p.reached(Point::ConfigSkipped, 1).await;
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
        let mut first = std::pin::pin!(try_attach_socket(&hub, &c, 1, attach_req(&x, true)));
        p.drive(&mut first, Point::DbResult, 1).await;
        let guard = p.lock_config().await;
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
                assert_eq!(
                    c.attach_slots.available_permits(),
                    crate::hub::CONNECTION_ATTACHES
                );
                assert!(
                    c.out
                        .drain()
                        .iter()
                        .all(|f| matches!(f, ServerFrame::Sessions { .. }))
                );
            }
            assert_eq!(
                hub.attach_slots.available_permits(),
                crate::hub::GLOBAL_ATTACHES
            );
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
                let request = try_attach_socket(&hub, &b, 2, attach_req(&x, false));
                assert!(matches!(
                    timeout(SESSION_STOP_WAIT, request).await,
                    Ok(Ok(()))
                ));
                assert_eq!(
                    b.attach_slots.available_permits(),
                    crate::hub::CONNECTION_ATTACHES - 1
                );
                assert_eq!(
                    hub.attach_slots.available_permits(),
                    crate::hub::GLOBAL_ATTACHES - 1
                );
                let frames = b.out.drain();
                let mut business = frames
                    .iter()
                    .filter(|f| !matches!(f, ServerFrame::Sessions { .. }));
                assert!(matches!(business.next(), Some(ServerFrame::Response {
                    id: 2, ok: true, result, error: None, code: None,
                }) if result["snapshot"]["info"]["id"] == x.id));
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
        let work =
            crate::hub::tests::paused(
                point,
                async move { try_attach_socket(&h, &conn, 1, req).await },
            );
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
        assert_eq!(
            hub.attach_slots.available_permits(),
            crate::hub::GLOBAL_ATTACHES
        );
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

    #[tokio::test]
    async fn close_db_error_keeps_draft_and_allows_retry() {
        let (hub, s) = fixture(false).await;
        persist(&hub, &s);
        assert!(hub.store.flush().is_ok());

        let db = hub.connect();
        db.execute_batch(
            "CREATE TRIGGER refuse_close BEFORE INSERT ON messages
             WHEN NEW.seq = 1
             BEGIN SELECT RAISE(ABORT, 'simulated_io_error'); END;",
        )
        .unwrap();

        s.lock().messages.push(user_message(
            MessageSource::Human,
            "copy this".into(),
            vec![],
        ));
        let edit = hub.update.session_edit().unwrap();
        let err = close_in_edit(&hub, &s, &edit).await;
        assert!(err.is_err());
        {
            let st = s.lock();
            assert!(!st.closed && st.info.closed_at.is_none());
            assert!(!st.text_base.conflicted());
            assert_eq!(st.messages.len(), 2);
            assert_eq!(st.messages[1].raw_text(), "copy this");
        }
        assert!(registered(&hub, &s));

        db.execute_batch("DROP TRIGGER refuse_close;").unwrap();
        hub.close_db(db);
        assert!(close_in_edit(&hub, &s, &edit).await.is_ok());
        assert!(!registered(&hub, &s));
        let saved = hub.store.load(&s.id).unwrap();
        assert_eq!(saved.messages.len(), 2);
        assert_eq!(saved.messages[1].raw_text(), "copy this");
    }

    #[tokio::test]
    async fn shutdown_all_persists_live_sessions() {
        let (hub, s) = fixture(false).await;
        let empty = new_live(&hub).await;
        let forced = new_live(&hub).await;
        forced.lock().force_persist = true;
        hub.shutdown.cancel();
        shutdown_all(&hub).await;
        assert!(hub.store.exists(&s.id));
        assert!(!hub.store.exists(&empty.id));
        assert!(hub.store.exists(&forced.id));
        assert!(!s.lock().text_base.conflicted());
    }

    #[test]
    fn resolve_model_without_configured_default_allows_empty_session() {
        let cfg = Config::default();
        let model = resolve_model(&cfg, ref_config::DEFAULT_AGENT, None).unwrap();
        assert_eq!(model, ModelRef::default());
    }
}
