//! Session-level operations shared by the request API and the peer tools:
//! create / load / close / persist.

use crate::hub::{Hub, SidIntent, SidLease};
use crate::session::{Session, SessionState, cancel_unfinished};
use crate::store::{SaveWait, TextBase};
use crate::update::SessionEdit;
use ref_config::Config;
use ref_proto::{HistoryChange, ModelRef, SessionEvent, SessionGoal, SessionInfo, SessionStatus};
use std::sync::Arc;
use std::time::Duration;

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

/// How long shutdown waits for each session to stop.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

/// Loads the merged config for `cwd` off the async runtime.
pub(crate) async fn load_config(hub: &Arc<Hub>, cwd: &str) -> Result<Config, String> {
    let _guard = hub.config_files_lock.lock().await;
    let hub = hub.clone();
    let cwd = cwd.to_string();
    tokio::task::spawn_blocking(move || hub.try_load_config(std::path::Path::new(&cwd)))
        .await
        .map_err(|_| "Config loading was interrupted.".to_string())?
        .map_err(|e| e.message)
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
    let cfg = load_config(hub, &cwd).await?;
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

/// Check only under the source session lock.
pub(crate) fn update_held(hub: &Hub, s: &Session, st: &SessionState) -> bool {
    st.handoff_queue.is_some() || hub.update.deferred_update_tool_for(&s.id).is_some()
}

fn watch_text_conflict(hub: &Arc<Hub>, s: &Arc<Session>) {
    let base = s.lock().text_base.clone();
    let notice = base.wait_conflict();
    let shutdown = hub.shutdown.clone();
    let (hub, session, base) = (Arc::downgrade(hub), Arc::downgrade(s), Arc::downgrade(&base));
    tokio::spawn(async move {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            failed = notice => if !failed { return; },
        }
        let (Some(hub), Some(s), Some(base)) = (hub.upgrade(), session.upgrade(), base.upgrade())
        else {
            return;
        };
        let st = s.lock();
        if registered(&hub, &s) && Arc::ptr_eq(&base, &st.text_base) && !hub.shutdown.is_cancelled() {
            hub.emit(&s.id, SessionEvent::Error { text: SAVE_CONFLICT.into() });
        }
    });
}

fn loaded(hub: &Hub, s: Arc<Session>, owner: Option<&SidLease>) -> Result<Arc<Session>, String> {
    let st = s.lock();
    if st.closed || !hub.loadable_for(&s.id, owner)?.is_some_and(|now| Arc::ptr_eq(&now, &s)) {
        return Err(SESSION_GONE.into());
    }
    drop(st);
    Ok(s)
}

/// Live session by id, loading it from disk if necessary.
pub async fn get_or_load(hub: &Arc<Hub>, id: &str) -> Result<Arc<Session>, String> {
    get_or_load_in(hub, id, None).await
}

async fn get_or_load_in(
    hub: &Arc<Hub>, id: &str, owner: Option<&SidLease>,
) -> Result<Arc<Session>, String> {
    let ticket = hub.load_ticket(id);
    if let Some(s) = hub.loadable_for(id, owner)? {
        return loaded(hub, s, owner);
    }
    let store = hub.store.clone();
    let id2 = id.to_string();
    let crate::store::LiveLoad { mut p, base, dup_anchor } =
        tokio::task::spawn_blocking(move || store.load_for_live(&id2))
        .await
        .map_err(|_| SESSION_GONE)?
        .map_err(|_| "Session not found or history unavailable.")?;
    #[cfg(test)]
    crate::hub::tests::pause_at("read-history");
    if let Some(s) = hub.loadable_for(id, owner)? {
        return loaded(hub, s, owner);
    }
    let cfg = load_config(hub, &p.info.cwd).await?;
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
        st.history_barrier = st.dup_anchor.is_some() || (st.window_start_seq > 0
            && !st.messages.first().is_some_and(|m| {
                m.role == ref_proto::Role::User && m.source == ref_proto::MessageSource::Compaction
            }));
        if st.window_start_seq < st.text_base.id_floor()
            || (st.history_barrier && (st.window_start_seq == 0 || st.dup_anchor.is_none()))
            || st.messages.iter().any(|m| !crate::store::valid_id(&m.id) || st.text_base.ambiguous(&m.id))
        {
            return Err(SESSION_GONE.into());
        }
        let first = st.writable_from().ok_or(SESSION_GONE)?;
        cancel_unfinished(&mut st.messages[first..], crate::engine::CANCELLED_OUTPUT, None);
        // Restore must instead commit its private candidate before installation.
        if owner.is_some() {
            return Err(SESSION_GONE.into());
        }
        let winner = hub.install_loaded(s.clone(), &ticket)?;
        if !Arc::ptr_eq(&winner, &s) {
            drop(st);
            return loaded(hub, winner, owner);
        }
        let (info, explicit) = apply_reloaded_config(hub, &mut st, cfg);
        (info, explicit, st.cfg.clone())
    };
    hub.session_installed();
    watch_text_conflict(hub, &s);
    hub.mcp.start_servers(&cfg);
    if info_changed || explicit_changed || had_closed_at {
        persist(hub, &s);
    }
    loaded(hub, s, owner)
}

/// Queue an (incremental) save of the session; sessions that never had a message are skipped.
pub fn persist(hub: &Hub, s: &Session) {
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
    hub.store.save_live(snapshot, st.text_base.clone())
}

pub(crate) fn persist_checked_locked(hub: &Hub, s: &Session, st: &SessionState, force: bool)
    -> Result<SaveWait, String> {
    if st.closed || !registered(hub, s) || st.text_base.conflicted() {
        return Err(SAVE_CONFLICT.into());
    }
    let Some(mut snapshot) = st.persisted_locked() else {
        st.text_base.mark_conflict();
        return Err(SAVE_CONFLICT.into());
    };
    snapshot.force_persist |= force;
    hub.store.save_checked(snapshot, st.text_base.clone()).map_err(|_| SAVE_CONFLICT.into())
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
            st.info.closed_at = self.previous;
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
    hub: &Hub, s: &Session, st: &SessionState, owner: &SidLease, peer: bool,
) -> Result<(), String> {
    if owner.sid != s.id || !matches!(owner.kind, SidIntent::Close | SidIntent::Delete)
        || !hub.owns_sid(owner) || st.closed || !registered(hub, s) || hub.shutdown.is_cancelled()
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
            "Cannot close \"{}\": it is a foreground session (a user is attached).", st.info.name
        ));
    }
    Ok(())
}

pub(crate) async fn close_in_edit(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    edit: &SessionEdit,
) -> Result<(), String> {
    let owner = hub.begin_sid(&s.id, SidIntent::Close)?;
    close_inner(hub, s, edit, &owner, false).await
}

pub(crate) async fn close_peer_in_edit(
    hub: &Arc<Hub>, s: &Arc<Session>, edit: &SessionEdit,
) -> Result<(), String> {
    let owner = hub.begin_sid(&s.id, SidIntent::Close)?;
    close_inner(hub, s, edit, &owner, true).await
}

pub(crate) async fn close_owned(
    hub: &Arc<Hub>, s: &Arc<Session>, edit: &SessionEdit, owner: &SidLease,
) -> Result<(), String> {
    if owner.kind != SidIntent::Delete {
        return Err(SESSION_GONE.into());
    }
    close_inner(hub, s, edit, owner, false).await
}

async fn close_inner(
    hub: &Arc<Hub>, s: &Arc<Session>, _edit: &SessionEdit, owner: &SidLease, peer: bool,
) -> Result<(), String> {
    {
        let mut st = s.lock();
        can_close(hub, s, &st, owner, peer)?;
        crate::engine::abort_locked(hub, s, &mut st, true);
    }
    if !crate::engine::wait_idle(s, SESSION_STOP_WAIT).await {
        return Err("The session did not stop in time.".into());
    }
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
    if !matches!(tokio::time::timeout_at(deadline, receipt).await, Ok(Ok(Ok(_)))) {
        return Err(SAVE_CONFLICT.into());
    }
    {
        let mut st = s.lock();
        if !st.closed || st.run.is_some() || !registered(hub, s) || !Arc::ptr_eq(&draft.base, &st.text_base) {
            return Err(SESSION_GONE.into());
        }
        if draft.base.conflicted() || tokio::time::Instant::now() >= deadline {
            return Err(SAVE_CONFLICT.into());
        }
        finish_close_owned(hub, s, &mut st, owner, closed_info.closed_at.ok_or(SESSION_GONE)?)?;
        draft.armed = false;
    }
    announce_closed(hub, closed_info).await;
    tracing::info!(session = %s.id, "session closed");
    Ok(())
}

/// Only after the final save (or sealed stash transfer) has been confirmed.
pub(crate) fn finish_close_owned(
    hub: &Arc<Hub>, s: &Arc<Session>, st: &mut SessionState, owner: &SidLease, at: i64,
) -> Result<(), String> {
    let prepared = match owner.kind {
        SidIntent::Close | SidIntent::Delete => st.closed && st.info.closed_at == Some(at),
        SidIntent::Stash => !st.closed,
        _ => false,
    };
    if !prepared || st.run.is_some() || owner.sid != s.id || !hub.owns_sid(owner) || !registered(hub, s) {
        return Err(SESSION_GONE.into());
    }
    st.closed = true;
    st.info.closed_at = Some(at);
    hub.retire_locked(s, owner)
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

/// Graceful shutdown: abort every run, persist all sessions, close MCP clients.
pub async fn shutdown_all(hub: &Arc<Hub>) {
    // Before the aborts below turn every session idle.
    hub.last_open.freeze(hub);
    let all = hub.sessions();
    for s in &all {
        crate::engine::abort(hub, s, true);
    }
    let edits = hub.update.settle_edits().await;
    let deadline = tokio::time::Instant::now() + SHUTDOWN_WAIT;
    let mut pending = Vec::new();
    for s in hub.sessions() {
        if s.lock().run.is_some() {
            crate::engine::abort(hub, &s, true);
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !crate::engine::wait_idle(&s, remaining).await {
            tracing::warn!("session still running at final save");
        }
        let st = s.lock();
        match persist_checked_locked(hub, &s, &st, false) {
            Ok(wait) => pending.push((st.text_base.clone(), wait)),
            Err(_) => tracing::warn!("session not saved on shutdown"),
        }
    }
    drop(edits);
    for (base, wait) in pending {
        let receipt = tokio::task::spawn_blocking(move || {
            wait.wait(deadline.saturating_duration_since(tokio::time::Instant::now()))
        });
        if !matches!(tokio::time::timeout_at(deadline, receipt).await, Ok(Ok(Ok(_)))) {
            base.mark_conflict();
            tracing::warn!("session save not confirmed on shutdown");
        }
    }
    let store = hub.store.clone();
    let flush = tokio::task::spawn_blocking(move || store.flush());
    if !matches!(tokio::time::timeout_at(deadline, flush).await, Ok(Ok(Ok(())))) {
        tracing::warn!("flushing the session store failed");
    }
    // No more writes to the last-open file: the next ref-server can claim
    // it while the MCP clients close.
    hub.last_open.release();
    hub.mcp.close_all().await;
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
    reload_all_with_warnings(hub, trigger_cwd, Vec::new()).await
}

/// Like [`reload_all`], merging `extra_warnings` into both the broadcast and returned list.
pub(crate) async fn reload_all_with_warnings(
    hub: &Arc<Hub>,
    trigger_cwd: Option<&str>,
    extra_warnings: Vec<String>,
) -> Result<Vec<String>, String> {
    let mut cwds = Vec::new();
    if let Some(c) = trigger_cwd.map(str::trim).filter(|c| !c.is_empty()) {
        cwds.push(hub.effective_cwd(c));
    }
    for s in hub.sessions() {
        let c = s.lock().info.cwd.clone();
        if !cwds.contains(&c) {
            cwds.push(c);
        }
    }
    if cwds.is_empty()
        && let Ok(cur) = std::env::current_dir()
    {
        cwds.push(hub.effective_cwd(&cur.to_string_lossy()));
    }

    let mut configs = std::collections::BTreeMap::new();
    let mut warnings = Vec::new();
    push_unique_warnings(&mut warnings, &extra_warnings);
    for cwd in &cwds {
        let cfg = load_config(hub, cwd).await?;
        push_unique_warnings(&mut warnings, &cfg.warnings);
        configs.insert(cwd.clone(), cfg);
    }

    // Include sessions created during the first pass in MCP reconciliation,
    // but finish every fallible load before mutating even the first session.
    let mut pending = Vec::new();
    for s in hub.sessions() {
        let (cwd, closed) = {
            let st = s.lock();
            (st.info.cwd.clone(), st.closed)
        };
        if closed {
            continue;
        }
        let cfg = match configs.get(&cwd) {
            Some(c) => c.clone(),
            None => {
                let c = load_config(hub, &cwd).await?;
                push_unique_warnings(&mut warnings, &c.warnings);
                configs.insert(cwd.clone(), c.clone());
                c
            }
        };
        pending.push((s, cwd, cfg));
    }
    for (s, cwd, cfg) in pending {
        let (info_changed, explicit_changed) = {
            let mut st = s.lock();
            if st.info.cwd != cwd || crate::api::editable(hub, &s, &st).is_err() {
                continue;
            }
            apply_reloaded_config(hub, &mut st, cfg)
        };
        if info_changed || explicit_changed {
            persist(hub, &s);
        }
    }

    let active_configs: Vec<Config> = configs.into_values().collect();
    hub.mcp.reconcile(&active_configs);
    hub.broadcast_config_changed(warnings.clone());
    Ok(warnings)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::session::user_message;
    use ref_proto::{MessageSource, Request};
    use std::sync::mpsc;

    thread_local! {
        static PAUSE: std::cell::RefCell<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn after_snapshot() {
        if let Some((paused, resume)) = PAUSE.take() {
            paused.send(()).unwrap();
            resume.recv_timeout(SESSION_STOP_WAIT).unwrap();
        }
    }

    pub(crate) async fn fixture(text_only: bool) -> (Arc<Hub>, Arc<Session>) {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("ref-ops-{}", crate::util::random_hex(8)));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        if text_only {
            assert!(std::fs::create_dir(dir.join(".attachments.lock")).is_ok());
        }
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        opts.config_loader = Arc::new(|_| Config::default());
        let hub = Hub::new(opts);
        let options = CreateOpts {
            cwd: dir.to_string_lossy().into_owned(),
            agent: None,
            model: None,
            name: None,
            unique_suffix: false,
            parent: None,
            must_report: false,
            goal: None,
        };
        let s = create_session(&hub, options).await.unwrap_or_else(|_| panic!("create"));
        s.lock().messages.push(user_message(
            MessageSource::Human,
            "keep".into(),
            vec![],
        ));
        (hub, s)
    }

    pub(crate) fn attach_req(s: &Session, foreground: bool) -> Request {
        Request::Attach { session_id: s.id.clone(), foreground, limit: None, goal: None }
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
        assert!(crate::api::handle(&hub, &d, attach_req(&a, true)).await.is_ok());
        let edit = hub.update.session_edit().unwrap_or_else(|_| panic!("edit"));
        assert!(close_peer_in_edit(&hub, &a, &edit).await.is_err());
        let (h, s) = (hub.clone(), a.clone());
        let close = crate::hub::tests::paused("retiring", async move { close_session(&h, &s).await });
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
            assert_eq!(c.out.drain().iter().filter(|f| matches!(f,
                ServerFrame::Event { event: SessionEvent::Closed, .. })).count(), count);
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
            assert_eq!(c.out.drain().iter().filter(|f| matches!(f, ServerFrame::Event {
                event: SessionEvent::Message { .. } | SessionEvent::Queue { .. }, .. })).count(), count);
        }
        for _ in 0..2 {
            let req = Request::Detach { session_id: b.id.clone() };
            assert!(handle(&hub, &watch, req).await.is_ok());
            assert_eq!(b.info().attached, 1);
        }
        close_session(&hub, &b).await;
        assert!(handle(&hub, &new, attach_req(&a, true)).await.is_ok());
        assert_eq!(hub.session(&a.id).expect("second reopen").info().attached, 1);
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
                        assert!(handle(&h, &old, Request::Detach { session_id }).await.is_ok());
                    }
                })
            };
            close_session(&hub, &a).await;
            let d = if point == "disconnect" { hub.add_conn() } else { c.clone() };
            d.lock().hello = true;
            assert!(handle(&hub, &d, attach_req(&a, true)).await.is_ok());
            d.out.drain();
            late.finish();
            assert!(d.lock().fg.contains(&a.id));
            assert_eq!(hub.session(&a.id).expect("replacement").info().attached, 1);
            assert!(!d.out.drain().iter().any(|f| matches!(f, ref_proto::ServerFrame::Event { .. })));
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
        let stale = hub.load_ticket(&s.id);
        let deleting = hub.begin_delete(&s.id).unwrap_or_else(|_| panic!("delete"));
        assert!(get_or_load(&hub, &s.id).await.is_err());
        assert!(hub.install_loaded(s.clone(), &stale).is_err());
        let during = hub.load_ticket(&s.id);
        drop(deleting);
        assert!(hub.install_loaded(s.clone(), &during).is_err());
        let reopened = get_or_load(&hub, &s.id).await.unwrap_or_else(|_| panic!("load"));
        assert!(!Arc::ptr_eq(&s, &reopened));
        let winner = hub.install_loaded(s.clone(), &stale).unwrap_or_else(|_| panic!("winner"));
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
    async fn shared_close_conflict_keeps_draft() {
        use ref_proto::ServerFrame;
        for case in ["failed", "pending", "close", "delete", "cancel", "success"] {
            let (hub, s) = fixture(false).await;
            let conn = hub.add_conn();
            conn.lock().hello = true;
            conn.lock().watch.insert(s.id.clone());
            persist(&hub, &s);
            assert!(hub.store.reference_lease().unwrap() && hub.store.exists(&s.id));
            let db = rusqlite::Connection::open(&hub.store.path).unwrap();
            let base = s.lock().text_base.clone();
            let queued = user_message(MessageSource::Human, "queued".into(), vec![]);
            {
                let mut st = s.lock();
                st.queue.push_back(queued.clone());
                st.messages.push(user_message(MessageSource::Human, "copy this".into(), vec![]));
            }
            let close = Request::Close { session_id: s.id.clone() };
            if case == "success" {
                assert!(crate::api::handle(&hub, &conn, close).await.is_ok());
                assert!(!registered(&hub, &s));
                assert_eq!(conn.out.drain().iter().filter(|f| matches!(f,
                    ServerFrame::Event { event: SessionEvent::Closed, .. })).count(), 1);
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
                let req = if case == "delete" { Request::Delete { session_id: s.id.clone() } } else { close };
                assert!(crate::api::handle(&hub, &conn, req).await.is_err());
            }
            assert!(registered(&hub, &s) && base.conflicted());
            assert!(conn.lock().watch.contains(&s.id));
            {
                let st = s.lock();
                assert!(Arc::ptr_eq(&base, &st.text_base) && !st.closed && st.info.closed_at.is_none());
                assert!(st.messages[1].raw_text() == "copy this" && st.queue.front().is_some_and(|m| m.id == queued.id));
            }
            assert!(hub.store.exists(&s.id));
            let count: i64 = db.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap();
            assert_eq!(count, 1);
            tokio::time::timeout(SESSION_STOP_WAIT, async {
                loop {
                    let frames = conn.out.drain();
                    assert!(!frames.iter().any(|f| matches!(f, ServerFrame::Event { event: SessionEvent::Closed, .. })));
                    if frames.iter().any(|f| matches!(f, ServerFrame::Event {
                        event: SessionEvent::Error { text }, .. } if text == SAVE_CONFLICT)) { break; }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            let request = Request::Attach { session_id: s.id.clone(), foreground: true, limit: None, goal: None };
            assert!(matches!(crate::api::handle(&hub, &conn, request).await, Ok(v) if v.to_string().contains("copy this")));
            assert!(conn.out.drain().iter().any(|f| matches!(f, ServerFrame::Toast { text, .. } if text == SAVE_CONFLICT)));
            let weak = Arc::downgrade(&s);
            hub.remove_session(&s.id);
            drop(s);
            assert!(weak.upgrade().is_none());
        }
    }

    #[tokio::test]
    async fn text_conflict_keeps_live_draft() {
        use ref_proto::ServerFrame;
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
                let db = rusqlite::Connection::open(&hub.store.path)
                    .unwrap_or_else(|_| panic!("fixture"));
                assert!(db.execute_batch("BEGIN IMMEDIATE").is_ok());
                {
                    let mut close = std::pin::pin!(close_in_edit(&hub, &s, &edit));
                    assert!(futures_util::poll!(&mut close).is_pending());
                    assert!(s.lock().closed);
                }
                assert!(db.execute_batch("ROLLBACK").is_ok());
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
                            if matches!(event, SessionEvent::Error { text } if text == SAVE_CONFLICT) {
                                return;
                            }
                        }
                    }
                    tokio::task::yield_now().await;
                }
            };
            assert!(tokio::time::timeout(SESSION_STOP_WAIT, notice).await.is_ok());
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
