//! Session-level operations shared by the request API and the peer tools:
//! create / load / close / persist.

use crate::hub::Hub;
use crate::session::{Session, cancel_unfinished};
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
    // Start connecting MCP servers in the background.
    hub.mcp.start_servers(&cfg);
    let s = Session::new(info, Vec::new(), cfg, false, false);
    s.lock().model_explicit = model_explicit;
    hub.insert_session(s.clone());
    if has_goal {
        s.lock().force_persist = true;
        persist(hub, &s);
    }
    tracing::info!(session = %s.id, "session created");
    Ok(s)
}

/// Live session by id, loading it from disk if necessary.
pub async fn get_or_load(hub: &Arc<Hub>, id: &str) -> Result<Arc<Session>, String> {
    if let Some(s) = hub.session(id) {
        return Ok(s);
    }
    let store = hub.store.clone();
    let id2 = id.to_string();
    let mut p = tokio::task::spawn_blocking(move || store.load_active_window(&id2))
        .await
        .map_err(|e| format!("loading session failed: {e}"))??;
    if let Some(s) = hub.session(id) {
        return Ok(s);
    }
    cancel_unfinished(&mut p.messages, crate::engine::CANCELLED_OUTPUT, None);
    let cfg = load_config(hub, &p.info.cwd).await?;
    if let Some(s) = hub.session(id) {
        return Ok(s);
    }
    let had_closed_at = p.info.closed_at.is_some();
    p.info.live = true;
    p.info.status = SessionStatus::Idle;
    p.info.attached = 0;
    p.info.closed_at = None;
    p.info.name = unique_name(hub, &p.info.name, Some(&p.info.id));
    hub.mcp.start_servers(&cfg);
    let s = Session::new(
        p.info,
        p.messages,
        Arc::new(Config::default()),
        p.reported,
        p.context_notice,
    );
    let (info_changed, explicit_changed) = {
        let mut st = s.lock();
        st.model_explicit = p.model_explicit;
        st.window_start_seq = p.window_start_seq;
        apply_reloaded_config(hub, &mut st, cfg)
    };
    hub.insert_session(s.clone());
    if info_changed || explicit_changed || had_closed_at {
        persist(hub, &s);
    }
    Ok(s)
}

/// Queue an (incremental) save of the session; sessions that never had a message are skipped.
pub fn persist(hub: &Hub, s: &Session) {
    let snapshot = s.persisted();
    #[cfg(test)]
    tests::after_snapshot();
    hub.store.save(snapshot);
}

/// Abort, persist and unload a live session; clients learn of the new history entry.
pub async fn close_session(hub: &Arc<Hub>, s: &Arc<Session>) {
    crate::engine::abort(hub, s, true);
    crate::engine::wait_idle(s, SESSION_STOP_WAIT).await;
    let persisted = {
        let mut st = s.lock();
        st.closed = true;
        st.info.closed_at = Some(ref_proto::now_ms());
        drop(st);
        s.persisted()
    };
    let closed_info = persisted.info.clone();
    hub.store.save(persisted);
    hub.emit(&s.id, SessionEvent::Closed);
    hub.remove_session(&s.id);
    let live_ids: Vec<String> = hub.infos().into_iter().map(|i| i.id).collect();
    let store = hub.store.clone();
    let sid = s.id.clone();
    if let Ok((saved, total)) = tokio::task::spawn_blocking(move || {
        let saved = store.exists(&sid);
        let total = store.total_history_sessions(&live_ids);
        (saved, total)
    })
    .await
        && saved
    {
        hub.broadcast_history_changed(
            Some(HistoryChange::Upserted {
                session: closed_info,
            }),
            total,
        );
    }
    tracing::info!(session = %s.id, "session closed");
}

/// Graceful shutdown: abort every run, persist all sessions, close MCP clients.
pub async fn shutdown_all(hub: &Arc<Hub>) {
    // Before the aborts below turn every session idle.
    hub.last_open.freeze(hub);
    let all = hub.sessions();
    for s in &all {
        crate::engine::abort(hub, s, true);
    }
    for s in &all {
        crate::engine::wait_idle(s, SHUTDOWN_WAIT).await;
        persist(hub, s);
    }
    let store = hub.store.clone();
    match tokio::task::spawn_blocking(move || store.flush()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("flushing the session store failed: {e}"),
        Err(e) => tracing::warn!("flush task failed: {e}"),
    }
    // The sessions are saved and nothing writes the file anymore: the next ref-server can claim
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
        pending.push((s, cfg));
    }
    for (s, cfg) in pending {
        let (info_changed, explicit_changed) = {
            let mut st = s.lock();
            if st.closed {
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
mod tests {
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

    async fn fixture() -> (Arc<Hub>, Arc<Session>) {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("ref-ops-{}", crate::util::random_hex(8)));
        assert!(std::fs::create_dir_all(&dir).is_ok());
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

    #[tokio::test]
    async fn late_save_cannot_restore_withdrawn_queue() {
        let (hub, s) = fixture().await;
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
        let reopened = get_or_load(&hub, &s.id).await.unwrap_or_else(|_| panic!("load"));
        assert!(!Arc::ptr_eq(&s, &reopened));
        s.lock().queue.push_back(queued);
        persist(&hub, &s);
        check();
        shutdown_all(&hub).await;
        check();
    }

    #[test]
    fn resolve_model_without_configured_default_allows_empty_session() {
        let cfg = Config::default();
        let model = resolve_model(&cfg, ref_config::DEFAULT_AGENT, None).unwrap();
        assert_eq!(model, ModelRef::default());
    }
}
