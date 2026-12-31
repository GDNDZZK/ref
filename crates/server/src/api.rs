//! Request dispatch for one frontend connection.

use crate::attachments::{self, Failure};
use crate::hub::{AttachPermits, Conn, Hub};
use crate::session::{
    MidLocation, PermReply, REMINDER_PREFIX, Session, SessionState, user_message,
};
use crate::util::lock;
use ref_proto::{
    AgentInfo, CommandInfo, GoalUpdate, HistoryChange, ImageData, Message, MessageSource,
    ModelInfo, Part, Request, Role, ServerConfigInfo, SessionInfo, SessionSnapshot,
};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

type Reply = Result<Value, ApiError>;

/// Error returned by [`handle`] and its helpers. `code` is set only for errors clients branch on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub message: String,
    pub code: Option<&'static str>,
}

impl ApiError {
    pub fn coded(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: Some(code),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        Self {
            message,
            code: None,
        }
    }
}

impl From<&str> for ApiError {
    fn from(message: &str) -> Self {
        Self {
            message: message.to_string(),
            code: None,
        }
    }
}

/// Sessions `ListHistory` returns when the client sets no limit.
const HISTORY_DEFAULT_LIMIT: usize = 100;
const HISTORY_MAX_LIMIT: usize = 1000;
/// Maximum number of queries accepted by `ResolveSessions`.
const RESOLVE_SESSIONS_MAX: usize = 100;
/// `ListHistory.creator` value meaning "sessions without a creator (user-created)".
const CREATOR_USER: &str = "user";
/// Files `ListFiles` returns by default, and at most.
const FILES_DEFAULT_LIMIT: usize = 50;
const FILES_MAX_LIMIT: usize = 500;

/// Binaries `ListBinaries` returns by default, and at most.
const BINARIES_DEFAULT_LIMIT: usize = 50;
const BINARIES_MAX_LIMIT: usize = 200;
const BINARIES_CACHE_TTL: Duration = Duration::from_secs(30);

const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

const SHELL_BUILTINS: &[&str] = &[
    "alias", "bg", "cd", "echo", "exit", "export", "false", "fg", "jobs", "kill", "pwd", "source",
    "test", "true", "type", "unset", "wait", "which",
];

const MOCK_DEV_BINARIES: &[&str] = &[
    "awk", "cargo", "cat", "curl", "find", "git", "grep", "ls", "node", "pnpm", "printf",
    "python3", "rg", "seq", "sleep",
];
/// Timeout of a `Shell` request (the `bash` tool takes seconds).
const SHELL_TIMEOUT_SECS: u64 = 600;

/// Time a ``!`cmd` `` in a command template may run.
const EXPAND_SHELL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a directory's file list is reused, and how many directories are cached.
const FILES_CACHE_TTL: Duration = Duration::from_secs(10);
const FILES_CACHE_MAX_DIRS: usize = 32;

fn live(hub: &Arc<Hub>, id: &str) -> Result<Arc<Session>, String> {
    hub.session(id)
        .filter(|s| !s.lock().closed)
        .ok_or_else(|| format!("Session {id} is not live (attach to it first)."))
}

fn resolve_req_cwd(hub: &Hub, conn: &Conn, cwd: Option<String>) -> String {
    cwd.filter(|c| !c.trim().is_empty())
        .map(|c| hub.effective_cwd(c.trim()))
        .unwrap_or_else(|| conn.lock().cwd.clone())
}

fn allowed_for_observer(req: &Request) -> bool {
    matches!(
        req,
        Request::Ping
            | Request::ListSessions
            | Request::WatchAll { .. }
            | Request::Attach { goal: None, .. }
            | Request::Detach { .. }
            | Request::Messages { .. }
            | Request::GetImage { .. }
            | Request::GetGoalFile { .. }
    )
}

/// Return the role checked here so Attach can bind it across admission and loading.
fn check_access(conn: &Conn, req: &Request) -> Result<bool, ApiError> {
    let readonly = conn.lock().readonly;
    if readonly && !allowed_for_observer(req) {
        return Err(ApiError::coded(
            ref_proto::ERR_READ_ONLY,
            "This connection is read-only (observer mode).",
        ));
    }
    Ok(readonly)
}

pub async fn handle(hub: &Arc<Hub>, conn: &Arc<Conn>, req: Request) -> Reply {
    let readonly = check_access(conn, &req)?;
    // Stash owns its edit. Shell, SetPinned, Close and Delete pass theirs on below.
    // Export can load and install a writable window, including unfinished-tool cleanup.
    let _edit = match &req {
        Request::CreateSession { .. }
        | Request::Prompt { .. }
        | Request::RemoveQueued { .. }
        | Request::SetCwd { .. }
        | Request::Compact { .. }
        | Request::Undo { .. }
        | Request::AnswerRestore { .. }
        | Request::SetModel { .. }
        | Request::SetAgent { .. }
        | Request::SetVariant { .. }
        | Request::Rename { .. }
        | Request::SetTitle { .. }
        | Request::SetGoal { .. }
        | Request::PeerCommand { .. }
        | Request::PermissionReply { .. }
        | Request::QuestionReply { .. }
        | Request::RetryNow { .. }
        | Request::RunToolNow { .. }
        | Request::Export { .. } => Some(hub.update.session_edit()?),
        _ => None,
    };
    match req {
        Request::Hello { .. } => Err("Hello was already received.".into()),
        Request::Ping => Ok(json!({})),
        Request::SetNotify { kinds } => {
            conn.lock().notify = kinds.into_iter().collect();
            Ok(json!({}))
        }
        Request::SetFocus { focused, sessions } => {
            let stamp = focused.then(|| hub.next_stamp());
            let mut st = conn.lock();
            st.focused = focused;
            st.shown = sessions.into_iter().collect();
            if let Some(stamp) = stamp {
                st.focus_stamp = stamp;
            }
            Ok(json!({}))
        }
        Request::ListDirs {
            path,
            cwd,
            include_files,
        } => {
            let base_cwd = resolve_req_cwd(hub, conn, cwd);
            list_dirs(hub, &base_cwd, &path, include_files).await
        }
        Request::Shutdown => {
            tracing::info!("shutdown requested by a client");
            hub.shutdown.cancel();
            Ok(json!({}))
        }
        Request::GetConfig { cwd } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            Ok(json!({ "config": config_info(hub, &cwd).await? }))
        }
        Request::ReloadConfig { cwd } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            let mut extra_warnings = Vec::new();
            if let Some(warning) =
                crate::subscriptions::refresh_active_if_subscribed(hub, Some(&cwd)).await
            {
                extra_warnings.push(warning);
            }
            let (cfg, warnings, mcp) =
                crate::ops::reload_all_with_warnings(hub, &cwd, extra_warnings).await?;
            let config = config_info_from(cfg, mcp);
            Ok(json!({ "config": config, "warnings": warnings }))
        }
        Request::GetConfigFiles { file, cwd } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            crate::config_files::get_config_files(hub, file, cwd).await
        }
        Request::PreviewConfigReset {
            file,
            expected_revision,
            content,
            release_ids,
            target,
        } => {
            crate::config_files::preview_config_reset(
                hub,
                file,
                expected_revision,
                content,
                release_ids,
                target,
            )
            .await
        }
        Request::SaveConfigFile {
            file,
            content,
            cwd,
            expected_revision,
            release_ids,
        } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            crate::config_files::save_config_file(
                hub,
                file,
                content,
                cwd,
                expected_revision,
                release_ids,
            )
            .await
        }
        Request::CreateConfigFile {
            label,
            clone_current,
            content,
            cwd,
            file,
            subscription,
        } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            crate::config_files::create_config_file(
                hub,
                label,
                clone_current,
                content,
                file,
                subscription,
                cwd,
            )
            .await
        }
        Request::SelectConfigFile { file, cwd } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            crate::config_files::select_config_file(hub, file, cwd).await
        }
        Request::DeleteConfigFile {
            file,
            cwd,
            expected_revision,
        } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            crate::config_files::delete_config_file(hub, file, cwd, expected_revision).await
        }
        Request::SetConfigSubscription {
            file,
            subscription,
            cwd,
            expected_revision,
        } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            crate::config_files::set_config_subscription(
                hub,
                file,
                subscription,
                cwd,
                expected_revision,
            )
            .await
        }
        Request::RefreshConfigSubscription { file, cwd } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            crate::config_files::refresh_config_subscription(hub, file, cwd).await
        }
        Request::ListBinaries { query, limit } => list_binaries(hub, &query, limit).await,
        Request::CompleteShell {
            cwd,
            line,
            cursor,
            limit,
        } => complete_shell(hub, conn, &cwd, &line, cursor, limit).await,
        Request::ListSessions => Ok(json!({ "sessions": hub.infos() })),
        Request::McpStatus { cwd } => {
            let cwd = resolve_req_cwd(hub, conn, cwd);
            let cfg = crate::ops::load_config(hub, &cwd).await?;
            Ok(json!({ "servers": hub.mcp.status(&cfg) }))
        }
        Request::ListHistory {
            cwd,
            limit,
            offset,
            exclude_live,
            creator,
            query,
        } => list_history(hub, cwd, creator, query, limit, offset, exclude_live).await,
        Request::CreateSession {
            cwd,
            agent,
            model,
            name,
            goal,
        } => {
            let s = crate::ops::create_session(
                hub,
                crate::ops::CreateOpts {
                    cwd,
                    agent,
                    model,
                    name,
                    unique_suffix: false,
                    parent: None,
                    must_report: false,
                    goal,
                },
            )
            .await?;
            Ok(json!({ "session": s.info() }))
        }
        req @ Request::Attach { .. } => {
            let snapshot = attach(hub, conn, req, readonly, std::convert::identity).await?;
            Ok(json!({ "snapshot": snapshot }))
        }
        Request::Messages {
            session_id,
            before,
            start_seq,
            end_seq,
            limit,
        } => messages(hub, session_id, before, start_seq, end_seq, limit).await,
        Request::GetImage {
            session_id,
            image_id,
        } => get_image(hub, conn, session_id, image_id).await,
        Request::GetGoalFile {
            session_id,
            message_id,
            call_id,
            path,
        } => get_goal_file(hub, session_id, message_id, call_id, path).await,
        Request::Detach { session_id } => {
            if let Some(s) = hub.session(&session_id) {
                #[cfg(test)]
                crate::hub::tests::pause_at("detach");
                hub.detach_bound(conn, &s);
            }
            Ok(json!({}))
        }
        Request::WatchAll { enabled } => {
            conn.lock().watch_all = enabled;
            Ok(json!({ "sessions": hub.infos() }))
        }
        Request::Prompt {
            session_id,
            text,
            images,
        } => {
            let s = live(hub, &session_id)?;
            if text.trim().is_empty() && images.is_empty() {
                return Err("Prompt is empty.".into());
            }
            if images.iter().any(ImageData::is_stub) {
                return Err("An attached image has no data.".into());
            }
            let plan = reload_config(hub, &s).await;
            #[cfg(test)]
            tests::after_prompt_reload();
            let plan = plan?;
            #[cfg(test)]
            tests::INGESTS.set(tests::INGESTS.get() + 1);
            let images = attachments::ingest(hub.store.clone(), images).await?;
            #[cfg(test)]
            crate::hub::tests::pause_at("prompt-ingested");
            let msg = user_message(MessageSource::Human, text, images);
            let id = msg.id.clone();
            let queued = crate::engine::submit_prompt(hub, &s, msg, plan)?;
            Ok(json!({ "queued": queued, "message_id": id }))
        }
        Request::RemoveQueued {
            session_id,
            message_id,
        } => remove_queued(hub, conn, &session_id, &message_id).await,
        Request::Shell {
            session_id,
            command,
        } => {
            let edit = hub.update.session_edit()?;
            let s = live(hub, &session_id)?;
            editable(hub, &s, &s.lock())?;
            let (hub2, s2) = (hub.clone(), s.clone());
            tokio::spawn(async move {
                let _edit = edit;
                run_shell(hub2, s2, command).await;
            });
            Ok(json!({}))
        }
        Request::Abort { session_id } => {
            let s = live(hub, &session_id)?;
            crate::engine::abort(hub, &s, true);
            Ok(json!({}))
        }
        Request::PermissionReply {
            session_id,
            call_id,
            allow,
            always,
        } => {
            let s = live(hub, &session_id)?;
            let tx = {
                let mut st = s.lock();
                editable(hub, &s, &st)?;
                st.perms
                    .iter_mut()
                    .find(|p| p.request.call_id == call_id)
                    .and_then(|p| p.tx.take())
            };
            match tx {
                Some(tx) => {
                    // A gone receiver means the waiting tool call already ended.
                    let _ = tx.send(PermReply { allow, always });
                    Ok(json!({}))
                }
                None => Err(ApiError::coded(
                    ref_proto::ERR_NO_PENDING_PERMISSION,
                    ref_proto::NO_PENDING_PERMISSION,
                )),
            }
        }
        Request::QuestionReply {
            session_id,
            call_id,
            answers,
        } => {
            let s = live(hub, &session_id)?;
            crate::question::reply(&s, &call_id, answers)?;
            Ok(json!({}))
        }
        Request::SetModel { session_id, model } => {
            let s = live(hub, &session_id)?;
            let info = {
                let mut st = s.lock();
                editable(hub, &s, &st)?;
                if st.cfg.model(&model).is_none() {
                    return Err(format!("Model {} is not configured.", model.key()).into());
                }
                if !st.model_explicit || st.info.model != model {
                    st.invalidate_route();
                }
                st.info.context =
                    crate::models::context_keeping_used(&st.cfg, &model, st.info.context.used);
                st.info.model = model;
                st.model_explicit = true;
                hub.emit_info(&st);
                st.info.clone()
            };
            crate::ops::persist(hub, &s);
            Ok(json!({ "session": info }))
        }
        Request::SetAgent { session_id, agent } => set_agent(hub, session_id, agent),
        Request::SetVariant {
            session_id,
            variant,
        } => set_variant(hub, session_id, variant),
        Request::Rename { session_id, name } => {
            let s = live(hub, &session_id)?;
            let name = crate::util::normalize_name(&name)?;
            if hub.name_taken(&name, Some(&session_id)) {
                return Err(format!("A live session named \"{name}\" already exists.").into());
            }
            {
                #[cfg(test)]
                crate::hub::tests::pause_at("rename");
                let mut st = s.lock();
                editable(hub, &s, &st)?;
                st.info.name = name;
                hub.emit_info(&st);
            }
            crate::ops::persist(hub, &s);
            Ok(json!({ "session": s.info() }))
        }
        Request::SetTitle { session_id, title } => {
            let s = live(hub, &session_id)?;
            let title = crate::title::normalize_manual_title(&title)?;
            {
                let mut st = s.lock();
                editable(hub, &s, &st)?;
                st.info.title = title;
                st.title_started = true;
                st.title_manual = true;
                hub.emit_info(&st);
            }
            crate::ops::persist(hub, &s);
            Ok(json!({ "session": s.info() }))
        }
        Request::SetGoal { session_id, goal } => {
            let s = live(hub, &session_id)?;
            let (cwd, current) = {
                let st = s.lock();
                (st.info.cwd.clone(), st.info.goal.clone())
            };
            let next = match goal {
                Some(g) => crate::goal::apply_update(
                    Path::new(&cwd),
                    hub.opts.home.as_deref(),
                    current.as_ref(),
                    GoalUpdate {
                        text: Some(g.text),
                        files: Some(g.files),
                    },
                )?,
                None => None,
            };
            #[cfg(test)]
            crate::hub::tests::pause_at("goal");
            let info = {
                let mut st = s.lock();
                editable(hub, &s, &st)?;
                if st.info.cwd != cwd || st.info.goal != current {
                    return Err("Session changed. Please retry.".into());
                }
                st.info.goal = next;
                if st.info.goal.is_some() {
                    st.force_persist = true;
                }
                hub.emit_info(&st);
                st.info.clone()
            };
            crate::ops::persist(hub, &s);
            Ok(json!({ "session": info }))
        }
        Request::SetPinned { session_id, pinned } => {
            let edit = hub.update.session_edit()?;
            if !crate::store::valid_id(&session_id) {
                return Err("Invalid session id".into());
            }
            let pinned_at = pinned.then(ref_proto::now_ms);
            if let Some(s) = hub.session(&session_id) {
                let info = {
                    let mut st = s.lock();
                    editable(hub, &s, &st)?;
                    st.info.pinned_at = pinned_at;
                    hub.emit_info(&st);
                    st.info.clone()
                };
                crate::ops::persist(hub, &s);
                Ok(json!({ "session": info }))
            } else {
                #[cfg(test)]
                crate::hub::tests::pause_at("pin-miss");
                let pin = hub.begin_sid(&session_id, crate::hub::SidIntent::Pin)?;
                let store = hub.store.clone();
                let sid = session_id.clone();
                let live_ids: Vec<String> = hub.infos().into_iter().map(|i| i.id).collect();
                let edit = Arc::new((edit, pin));
                let worker = edit.clone();
                #[cfg(test)]
                let gate = tests::PIN_WORKER.take();
                let (info, total) = tokio::task::spawn_blocking(move || {
                    let _edit = worker;
                    #[cfg(test)]
                    if let Some((hit, release)) = gate {
                        assert!(hit.send(()).is_ok());
                        assert!(release.recv_timeout(crate::ops::SESSION_STOP_WAIT).is_ok());
                    }
                    let info = store.set_pinned(&sid, pinned_at)?;
                    let total = store.total_history_sessions(&live_ids);
                    Ok::<_, String>((info, total))
                })
                .await
                .map_err(|_| "Session pin could not be confirmed.")??;
                let Some(info) = info else {
                    return Err(format!("Session {session_id} not found").into());
                };
                hub.broadcast_history_changed(
                    Some(HistoryChange::Pinned {
                        session: info.clone(),
                    }),
                    total,
                );
                Ok(json!({ "session": info }))
            }
        }
        Request::SetCwd { session_id, path } => {
            let s = live(hub, &session_id)?;
            set_cwd(hub, &s, &path).await?;
            Ok(json!({ "session": s.info() }))
        }
        Request::Compact { session_id } => {
            let s = live(hub, &session_id)?;
            #[cfg(test)]
            crate::hub::tests::pause_at("compact");
            crate::engine::start_custom_run(hub, &s, crate::compaction::manual)?;
            Ok(json!({}))
        }
        Request::PeerCommand {
            session_id,
            command,
            args,
        } => {
            let s = live(hub, &session_id)?;
            let text = crate::peers::user_command(hub, &s, &command, &args)?;
            Ok(json!({ "text": text }))
        }
        Request::Undo {
            session_id,
            message_id,
        } => undo(hub, conn, session_id, message_id).await,
        Request::Close { session_id } => {
            let edit = hub.update.session_edit()?;
            if !crate::store::valid_id(&session_id) {
                return Err("Invalid session id".into());
            }
            let s = live(hub, &session_id)?;
            crate::ops::close_in_edit(hub, &s, &edit).await?;
            Ok(json!({}))
        }
        Request::Delete { session_id } => {
            let edit = hub.update.session_edit()?;
            let deleting = Arc::new(hub.begin_delete(&session_id)?);
            let store = hub.store.clone();
            let sid = session_id.clone();
            const REFUSED: &str = "Session deletion could not be confirmed.";
            tokio::task::spawn_blocking(move || store.check_delete(&sid))
                .await
                .map_err(|_| REFUSED)?
                .map_err(|_| REFUSED)?;
            if let Some(s) = hub.session(&session_id) {
                crate::ops::close_owned(hub, &s, &edit, &deleting).await?;
            }
            let _guard = hub.stash_lock.lock().await;
            let store = hub.store.clone();
            let sid = session_id.clone();
            let live_ids: Vec<String> = hub.infos().into_iter().map(|i| i.id).collect();
            let leases = Arc::new((edit, deleting));
            let worker = leases.clone();
            let (groups_changed, total) = tokio::task::spawn_blocking(move || {
                let _leases = worker;
                let groups_changed = store.delete_session(&sid)?;
                let total = store.total_history_sessions(&live_ids);
                Ok::<_, String>((groups_changed, total))
            })
            .await
            .map_err(|_| REFUSED)?
            .map_err(|_| REFUSED)?;
            hub.broadcast_history_changed(Some(HistoryChange::Deleted { session_id }), total);
            if groups_changed {
                let groups = crate::stash::list_groups_hydrated(hub).await?;
                hub.broadcast_groups_changed(groups);
            }
            Ok(json!({}))
        }
        Request::ExpandCommand { name, args, cwd } => {
            let cwd = hub.effective_cwd(&cwd);
            let cfg = crate::ops::load_config(hub, &cwd).await?;
            let Some(cmd) = cfg.commands.get(&name) else {
                return Err(format!("Unknown command: /{name}").into());
            };
            let text = expand_template(&cmd.template, &args);
            let text = expand_shell(&text, &cwd).await;
            Ok(json!({ "text": text }))
        }
        Request::ListFiles { cwd, query, limit } => {
            let cwd = hub.effective_cwd(&cwd);
            let files = list_files(hub, &cwd).await?;
            let limit = limit
                .unwrap_or(FILES_DEFAULT_LIMIT)
                .clamp(1, FILES_MAX_LIMIT);
            let res = tokio::task::spawn_blocking(move || fuzzy_filter(&files, &query, limit))
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "files": res }))
        }
        Request::Export { session_id, path } => export(hub, session_id, path).await,
        Request::RetryNow { session_id } => {
            let s = live(hub, &session_id)?;
            Ok(json!({ "retried": crate::engine::retry_now(&s) }))
        }
        Request::RunToolNow {
            session_id,
            call_id,
        } => {
            let s = live(hub, &session_id)?;
            Ok(json!({ "ran": crate::engine::run_tool_now(&s, call_id.as_deref()) }))
        }
        Request::ListGroups => crate::stash::list_groups(hub).await,
        Request::StashAll { name } => crate::stash::stash_all(hub, name).await,
        Request::CreateGroup {
            name,
            session_ids,
            stash_live,
        } => crate::stash::create_group(hub, name, session_ids, stash_live).await,
        Request::RenameGroup { group_id, name } => {
            crate::stash::rename_group(hub, group_id, name).await
        }
        Request::SetGroupLocked { group_id, locked } => {
            crate::stash::set_group_locked(hub, group_id, locked).await
        }
        Request::DeleteGroup { group_id } => crate::stash::delete_group(hub, group_id).await,
        Request::AddToGroup {
            group_id,
            session_id,
            position,
            stash_live,
        } => crate::stash::add_to_group(hub, group_id, session_id, position, stash_live).await,
        Request::MoveGroupMember {
            from_group_id,
            to_group_id,
            session_id,
            position,
            stash_live,
        } => {
            crate::stash::move_group_member(
                hub,
                from_group_id,
                to_group_id,
                session_id,
                position,
                stash_live,
            )
            .await
        }
        Request::RemoveFromGroup {
            group_id,
            session_id,
        } => crate::stash::remove_from_group(hub, group_id, session_id).await,
        Request::MergeGroups {
            source_group_id,
            target_group_id,
        } => crate::stash::merge_groups(hub, source_group_id, target_group_id).await,
        Request::RestoreGroup { group_id } => crate::stash::restore_group(hub, group_id).await,
        Request::RestoreGroupMember {
            group_id,
            session_id,
        } => crate::stash::restore_group_member(hub, group_id, session_id).await,
        Request::ResolveSessions { queries } => resolve_sessions(hub, queries).await,
        Request::GetUpdateStatus => {
            let is_local = conn.lock().is_local;
            let status = hub.update.status_for(is_local);
            Ok(json!({ "status": status }))
        }
        Request::CheckUpdate {
            force,
            include_prerelease,
        } => {
            let (is_local, cwd) = {
                let st = conn.lock();
                (st.is_local, st.cwd.clone())
            };
            let outcome = hub
                .update
                .check_update(
                    hub,
                    &cwd,
                    force.unwrap_or(false),
                    include_prerelease,
                    is_local,
                )
                .await?;
            let mut obj = json!({ "status": outcome.status });
            if let Some(catalog) = outcome.catalog {
                obj["catalog"] = serde_json::to_value(catalog)
                    .map_err(|e| format!("failed to serialize release catalog: {e}"))?;
            }
            Ok(obj)
        }
        Request::ListReleases {
            page,
            per_page,
            include_prerelease,
            summary_only,
        } => {
            let cwd = conn.lock().cwd.clone();
            let list = hub
                .update
                .list_releases(
                    hub,
                    &cwd,
                    page,
                    per_page,
                    include_prerelease,
                    summary_only.unwrap_or(false),
                )
                .await?;
            serde_json::to_value(list)
                .map_err(|e| format!("failed to serialize release list: {e}").into())
        }
        Request::GetReleaseNotes { tag } => {
            let cwd = conn.lock().cwd.clone();
            let summary = hub.update.get_release_notes(hub, &cwd, &tag).await?;
            serde_json::to_value(summary)
                .map_err(|e| format!("failed to serialize release summary: {e}").into())
        }
        Request::ApplyUpdate {
            tag,
            include_prerelease,
        } => {
            let (is_local, cwd) = {
                let st = conn.lock();
                (st.is_local, st.cwd.clone())
            };
            if !is_local {
                return Err("Updates can only be applied from a local connection.".into());
            }
            let status = hub
                .update
                .apply_update(hub, &cwd, tag, include_prerelease, None)
                .await?;
            Ok(json!({ "status": status }))
        }
        Request::AckUpdated => {
            let is_local = conn.lock().is_local;
            let status = hub.update.ack_updated(hub, is_local);
            Ok(json!({ "status": status }))
        }
        Request::AnswerRestore { accept } => crate::last_open::answer(hub, accept).await,
    }
}

fn history_sort_key(
    s: &SessionInfo,
) -> (
    std::cmp::Reverse<bool>,
    std::cmp::Reverse<i64>,
    std::cmp::Reverse<i64>,
    std::cmp::Reverse<&str>,
) {
    (
        std::cmp::Reverse(s.pinned_at.is_some()),
        std::cmp::Reverse(s.pinned_at.unwrap_or(0)),
        std::cmp::Reverse(s.closed_at.unwrap_or(s.updated_at)),
        std::cmp::Reverse(s.id.as_str()),
    )
}

fn cmp_history(a: &SessionInfo, b: &SessionInfo) -> std::cmp::Ordering {
    history_sort_key(a).cmp(&history_sort_key(b))
}

/// Merges sorted `matched_live` and `db_slice` (which starts at `db_offset = offset - k`, where
/// `k = offset.min(matched_live.len())` and `db_slice` holds up to `limit + k` items) into the exact
/// `[offset..offset + limit]` window of the combined sorted stream.
fn merge_history_page(
    matched_live: Vec<SessionInfo>,
    db_slice: Vec<SessionInfo>,
    offset: usize,
    limit: usize,
) -> Vec<SessionInfo> {
    if limit == 0 {
        return Vec::new();
    }
    if db_slice.is_empty() {
        return matched_live.into_iter().skip(offset).take(limit).collect();
    }
    let k = offset.min(matched_live.len());
    let first_db = &db_slice[0];
    let m = matched_live.partition_point(|s| cmp_history(s, first_db) == std::cmp::Ordering::Less);
    let drop_live = m.min(k);
    let skip = k.saturating_sub(m);

    let cap = limit.min(
        matched_live
            .len()
            .saturating_sub(drop_live)
            .saturating_add(db_slice.len()),
    );
    let mut live_iter = matched_live.into_iter().skip(drop_live).peekable();
    let mut db_iter = db_slice.into_iter().peekable();
    let mut out = Vec::with_capacity(cap);
    let mut skipped = 0usize;
    while out.len() < limit {
        let take_live = match (live_iter.peek(), db_iter.peek()) {
            (Some(l), Some(d)) => cmp_history(l, d) != std::cmp::Ordering::Greater,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        let item = if take_live {
            live_iter.next().expect("peeked live")
        } else {
            db_iter.next().expect("peeked db")
        };
        if skipped < skip {
            skipped += 1;
        } else {
            out.push(item);
        }
    }
    out
}

/// Persisted and live sessions matching optional `cwd`, `creator`, and `query`, newest first.
async fn list_history(
    hub: &Arc<Hub>,
    cwd: Option<String>,
    creator: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    exclude_live: Option<bool>,
) -> Reply {
    let cwd = crate::store::normalize_filter(cwd);
    let creator = crate::store::normalize_filter(creator);
    let query = crate::store::normalize_filter(query);
    let limit = limit
        .unwrap_or(HISTORY_DEFAULT_LIMIT)
        .min(HISTORY_MAX_LIMIT);
    let offset = offset.unwrap_or(0);
    let exclude_live = exclude_live.unwrap_or(false);
    let live: Vec<SessionInfo> = hub.infos();
    let exclude_ids: Vec<String> = live.iter().map(|i| i.id.clone()).collect();

    let extra_creator_ids: Vec<String> = match creator.as_deref() {
        Some(cr) if cr != CREATOR_USER => {
            let cr_lower = cr.to_lowercase();
            live.iter()
                .filter(|s| s.name.to_lowercase() == cr_lower)
                .map(|s| s.id.clone())
                .collect()
        }
        _ => Vec::new(),
    };

    if exclude_live {
        let store = hub.store.clone();
        let (db_slice, total) = tokio::task::spawn_blocking(move || {
            store.page_for_excluding(
                crate::store::SessionQuery {
                    cwd,
                    creator,
                    extra_creator_ids,
                    query,
                    exclude_ids,
                },
                limit,
                offset,
            )
        })
        .await
        .map_err(|e| e.to_string())?;
        return Ok(json!({ "sessions": db_slice, "total": total }));
    }

    let mut matched_live = filter_live_sessions(
        hub,
        &live,
        cwd.as_deref(),
        creator.as_deref(),
        query.as_deref(),
    )
    .await?;
    matched_live.sort_by(cmp_history);

    let live_len = matched_live.len();
    let k = offset.min(live_len);
    let db_offset = offset - k;
    let db_limit = if limit == 0 {
        0
    } else {
        limit.saturating_add(k)
    };

    let store = hub.store.clone();
    let (db_slice, db_total) = tokio::task::spawn_blocking(move || {
        store.page_for_excluding(
            crate::store::SessionQuery {
                cwd,
                creator,
                extra_creator_ids,
                query,
                exclude_ids,
            },
            db_limit,
            db_offset,
        )
    })
    .await
    .map_err(|e| e.to_string())?;

    let total = live_len + db_total;
    let list = if limit == 0 || offset >= total {
        Vec::new()
    } else {
        merge_history_page(matched_live, db_slice, offset, limit)
    };
    Ok(json!({ "sessions": list, "total": total }))
}

async fn resolve_sessions(hub: &Arc<Hub>, queries: Vec<String>) -> Reply {
    use std::collections::{BTreeMap, HashSet};

    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for raw in queries {
        let q = raw.trim();
        if q.is_empty() {
            continue;
        }
        if seen.insert(q.to_string()) {
            normalized.push(q.to_string());
            if normalized.len() >= RESOLVE_SESSIONS_MAX {
                break;
            }
        }
    }

    if normalized.is_empty() {
        return Ok(json!({ "resolved": BTreeMap::<String, Option<String>>::new() }));
    }

    let live = hub.infos();
    let live_ids: HashSet<String> = live.iter().map(|s| s.id.clone()).collect();
    let mut resolved: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut remaining = Vec::new();

    for q in normalized {
        if live_ids.contains(&q) {
            resolved.insert(q.clone(), Some(q));
            continue;
        }
        let mut matched_id: Option<&str> = None;
        let mut ambiguous = false;
        for s in &live {
            if s.name == q {
                if matched_id.is_some() {
                    ambiguous = true;
                    break;
                }
                matched_id = Some(s.id.as_str());
            }
        }
        if ambiguous {
            resolved.insert(q, None);
        } else if let Some(id) = matched_id {
            resolved.insert(q, Some(id.to_string()));
        } else {
            remaining.push(q);
        }
    }

    if !remaining.is_empty() {
        let store = hub.store.clone();
        let db_queries = remaining.clone();
        let db_resolved =
            tokio::task::spawn_blocking(move || store.resolve_sessions(&db_queries, live_ids))
                .await
                .map_err(|e| e.to_string())??;
        for q in remaining {
            resolved.insert(q, None);
        }
        resolved.extend(db_resolved);
    }

    Ok(json!({ "resolved": resolved }))
}

async fn filter_live_sessions(
    hub: &Arc<Hub>,
    live: &[SessionInfo],
    cwd: Option<&str>,
    creator: Option<&str>,
    query: Option<&str>,
) -> Result<Vec<SessionInfo>, ApiError> {
    if cwd.is_none() && creator.is_none() && query.is_none() {
        return Ok(live.to_vec());
    }
    let mut by_id: std::collections::HashMap<String, SessionInfo> =
        live.iter().map(|s| (s.id.clone(), s.clone())).collect();
    if creator.is_some() || query.is_some() {
        let missing_parents: Vec<String> = live
            .iter()
            .filter_map(|s| s.parent.as_deref())
            .filter(|pid| !pid.is_empty() && !by_id.contains_key(*pid))
            .map(str::to_string)
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        if !missing_parents.is_empty() {
            let store = hub.store.clone();
            let parents = tokio::task::spawn_blocking(move || store.infos(missing_parents))
                .await
                .map_err(|e| e.to_string())?
                .inspect_err(|e| tracing::warn!("loading the parent sessions failed: {e}"))
                .unwrap_or_default();
            for p in parents {
                by_id.entry(p.id.clone()).or_insert(p);
            }
        }
    }
    let creator_lower = creator.map(str::to_lowercase);
    let query_lower = query.map(str::to_lowercase);
    Ok(live
        .iter()
        .filter(|s| {
            if let Some(c) = cwd
                && s.cwd != c
            {
                return false;
            }
            let parent_id = s.parent.as_deref().filter(|p| !p.is_empty());
            let parent = parent_id.and_then(|pid| by_id.get(pid));
            if let Some(cr) = creator {
                if cr == CREATOR_USER {
                    if parent_id.is_some() {
                        return false;
                    }
                } else {
                    let cr_lower = creator_lower.as_deref().unwrap_or(cr);
                    let matched = parent_id.is_some_and(|pid| {
                        pid == cr || parent.is_some_and(|p| p.name.to_lowercase() == cr_lower)
                    });
                    if !matched {
                        return false;
                    }
                }
            }
            if let Some(q) = query_lower.as_deref() {
                let contains = |hay: &str| hay.to_lowercase().contains(q);
                let hit = contains(&s.title)
                    || contains(&s.name)
                    || contains(&s.cwd)
                    || contains(&s.id)
                    || parent_id.is_some_and(contains)
                    || parent.is_some_and(|p| contains(&p.name) || contains(&p.title));
                if !hit {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect())
}

fn attach_warning(conn: &Conn, readonly: bool, sid: &str, text: &str) {
    let frame = if readonly {
        ref_proto::ServerFrame::Event {
            session_id: sid.into(),
            event: ref_proto::SessionEvent::Error { text: text.into() },
        }
    } else {
        ref_proto::ServerFrame::Toast {
            level: ref_proto::ToastLevel::Warn,
            text: text.into(),
        }
    };
    conn.send(frame);
}

async fn acquire_attach(hub: &Hub, conn: &Conn) -> Result<AttachPermits, ApiError> {
    const STOPPED: &str = "Connection closed.";
    // The serial reader waits here, before acquiring an edit or touching the
    // session registry. Cancelling either wait drops any partial acquisition.
    tokio::select! {
        biased;
        _ = conn.kill.cancelled() => Err(STOPPED.into()),
        _ = hub.shutdown.cancelled() => Err(STOPPED.into()),
        result = async {
            let local = conn.attach_slots.clone().acquire_owned().await.map_err(|_| STOPPED)?;
            let global = hub.attach_slots.clone().acquire_owned().await.map_err(|_| STOPPED)?;
            Ok(AttachPermits { _connection: local, _global: global })
        } => result,
    }
}

pub(crate) async fn attach_socket(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    id: u64,
    req: Request,
) -> Result<(), ApiError> {
    let readonly = check_access(conn, &req)?;
    if !matches!(&req, Request::Attach { .. }) {
        return Err("Expected Attach.".into());
    }
    let permits = acquire_attach(hub, conn).await?;
    attach(hub, conn, req, readonly, move |snapshot| {
        conn.out.enqueue_attach(id, snapshot, permits);
    })
    .await
}

/// `accept` can only move out the value or append the complete typed reply.
/// It runs under the session lock; never encode, await or re-enter here.
async fn attach<T>(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    req: Request,
    readonly: bool,
    accept: impl FnOnce(SessionSnapshot) -> T,
) -> Result<T, ApiError> {
    let Request::Attach {
        session_id,
        foreground,
        limit,
        goal,
    } = req
    else {
        return Err("Expected Attach.".into());
    };
    if conn.kill.is_cancelled() || hub.shutdown.is_cancelled() || conn.lock().readonly != readonly {
        return Err("Connection closed.".into());
    }
    let _edit = hub.update.session_edit()?;
    if !crate::store::valid_id(&session_id) {
        return Err(crate::hub::LOAD_UNAVAILABLE.into());
    }
    let s = if readonly {
        live(hub, &session_id)?
    } else {
        crate::ops::load_for_attach(hub, &session_id, conn).await?
    };
    if conn.kill.is_cancelled() || hub.shutdown.is_cancelled() || conn.lock().readonly != readonly {
        return Err("Connection closed.".into());
    }
    let next_goal = match goal.filter(|u| !u.is_empty()) {
        Some(update) => {
            let (cwd, current) = {
                let st = s.lock();
                (st.info.cwd.clone(), st.info.goal.clone())
            };
            let next = crate::goal::apply_update(
                Path::new(&cwd),
                hub.opts.home.as_deref(),
                current.as_ref(),
                update,
            )?;
            Some((cwd, current, next))
        }
        None => None,
    };
    let foreground = if readonly { false } else { foreground };
    let (accepted, goal_changed, opened_in_front) = {
        let mut st = s.lock();
        if !same_live(hub, &s, &st)
            || !hub
                .loadable_session(&s.id)?
                .is_some_and(|now| Arc::ptr_eq(&now, &s))
        {
            return Err("Session is no longer available.".into());
        }
        let change = if let Some((cwd, current, next)) = next_goal {
            if st.info.cwd != cwd || st.info.goal != current {
                return Err("Session changed. Please retry.".into());
            }
            (st.info.goal != next).then_some(next)
        } else {
            None
        };
        let goal_changed = change.is_some();
        if goal_changed && st.text_base.conflicted() {
            return Err(crate::ops::SAVE_CONFLICT.into());
        }
        #[cfg(test)]
        crate::hub::tests::pause_at("register");
        let opened_in_front = {
            let mut c = conn.lock();
            if conn.kill.is_cancelled() || hub.shutdown.is_cancelled() || c.readonly != readonly {
                return Err("Session is no longer available.".into());
            }
            if let Some(next) = change {
                st.info.goal = next;
                if st.info.goal.is_some() {
                    st.force_persist = true;
                }
            }
            if foreground {
                c.watch.remove(&session_id);
                if c.fg.insert(session_id.clone()) {
                    st.info.attached += 1;
                }
            } else if !c.fg.contains(&session_id) {
                c.watch.insert(session_id.clone());
            }
            foreground && c.frontend
        };
        let total_messages = st.window_start_seq + st.messages.len() as u64;
        let messages = st.display_page(limit);
        let start_seq = total_messages.saturating_sub(messages.len() as u64);
        let more_before = start_seq > 0;
        let queued = st
            .queue
            .iter()
            .map(|msg| {
                let mut msg = msg.clone();
                msg.strip_image_data();
                msg
            })
            .collect();
        let snapshot = SessionSnapshot {
            info: st.info.clone(),
            messages,
            more_before,
            total_messages,
            start_seq,
            layout_metas: Vec::new(),
            last_compaction_seq: st.last_compaction_seq(),
            pending_permissions: st.perms.iter().map(|p| p.request.clone()).collect(),
            pending_questions: st.questions.iter().map(|p| p.request.clone()).collect(),
            queued,
        };
        let accepted = accept(snapshot);
        if !readonly {
            hub.emit_info(&st);
        }
        let conflict = st.text_base.conflicted();
        if readonly && conflict && st.history_barrier {
            let both = crate::ops::combined_conflict();
            attach_warning(conn, readonly, &session_id, &both);
        } else {
            if st.history_barrier {
                attach_warning(conn, readonly, &session_id, HISTORY_BARRIER);
            }
            if conflict {
                attach_warning(conn, readonly, &session_id, crate::ops::SAVE_CONFLICT);
            }
        }
        (accepted, goal_changed, opened_in_front)
    };
    if opened_in_front {
        hub.last_open.note_viewed(&session_id);
        #[cfg(test)]
        if let Some(p) = hub.w3_probe.get() {
            p.hit(crate::ops::tests::Point::Viewed);
        }
    }
    if goal_changed {
        crate::ops::persist(hub, &s);
    }
    Ok(accepted)
}

/// Syntax is not proof: only Messages.before may use this candidate, after
/// comparing it with the actual projection for this session and window.
fn parse_anchor(id: &str) -> Option<u64> {
    let raw = id
        .strip_prefix("history-gap@")
        .or_else(|| id.strip_prefix("history-dup@"))?;
    let number = |s: &str| {
        let n = s.parse::<u64>().ok()?;
        (s == n.to_string()).then_some(n)
    };
    if let Some((seq, suffix)) = raw.split_once('@') {
        if number(suffix)? == 0 {
            return None;
        }
        number(seq)
    } else {
        number(raw)
    }
}

fn disk_anchor(
    store: &crate::store::Store,
    sid: &str,
    id: &str,
    window: u64,
) -> Result<u64, &'static str> {
    let seq = if crate::store::valid_id(id) {
        store
            .message_seq(sid, id, Some(window))
            .map_err(|_| MESSAGE_GONE)?
            .ok_or(MESSAGE_GONE)?
    } else {
        parse_anchor(id).ok_or(MESSAGE_GONE)?
    };
    if seq >= window {
        return Err(MESSAGE_GONE);
    }
    let end = seq.checked_add(1).ok_or(MESSAGE_GONE)?;
    let row = store
        .load_display_range(sid, seq, end, window)
        .map_err(|_| MESSAGE_GONE)?;
    if !matches!(row.as_slice(), [m] if m.id == id) {
        return Err(MESSAGE_GONE);
    }
    Ok(seq)
}

/// No real resident may occupy an alias. Check even the off-page portion
/// of the window and all queued/held IDs against each disk projection.
fn page_disjoint(st: &SessionState, disk: &[Message]) -> bool {
    let mut ids = std::collections::HashSet::new();
    let real = |m: &Message| crate::store::valid_id(&m.id) && !st.text_base.ambiguous(&m.id);
    if st.window_start_seq < st.text_base.id_floor()
        || !st
            .messages
            .iter()
            .chain(&st.queue)
            .all(|m| real(m) && ids.insert(m.id.as_str()))
    {
        return false;
    }
    for held in st.handoff_queue.iter().flat_map(|q| q.iter()) {
        if !real(held) {
            return false;
        }
        ids.insert(held.id.as_str());
    }
    disk.iter()
        .all(|m| !st.text_base.ambiguous(&m.id) && ids.insert(m.id.as_str()))
}

async fn prefix_clear(
    store: &crate::store::Store,
    sid: &str,
    window: u64,
    ids: Vec<String>,
) -> bool {
    if window == 0 || ids.is_empty() {
        return store.check_prefix(sid, window, ids).is_ok();
    }
    let store = store.clone();
    let sid = sid.to_owned();
    matches!(
        tokio::task::spawn_blocking(move || store.check_prefix(&sid, window, ids)).await,
        Ok(Ok(()))
    )
}

/// The resident part of one byte-capped projection. Keep positions and IDs,
/// not stale contents or disk aliases, across the prefix read.
struct ResidentPage {
    first: usize,
    ids: Vec<String>,
}

impl ResidentPage {
    fn capture(first: usize, rows: &[Message]) -> Self {
        Self {
            first,
            ids: rows.iter().map(|m| m.id.clone()).collect(),
        }
    }

    fn matches(&self, first: usize, rows: &[Message]) -> bool {
        first == self.first && rows.iter().map(|m| &m.id).eq(&self.ids)
    }

    async fn prove(
        &self,
        store: &crate::store::Store,
        sid: &str,
        window: u64,
        before: Option<&str>,
    ) -> Result<(), ApiError> {
        let mut ids = self.ids.clone();
        if let Some(anchor) = before {
            ids.push(anchor.to_owned());
        }
        if !prefix_clear(store, sid, window, ids).await {
            return Err(MESSAGE_GONE.into());
        }
        #[cfg(test)]
        crate::hub::tests::pause_at("page-prefix-checked");
        Ok(())
    }
}

async fn messages(
    hub: &Arc<Hub>,
    session_id: String,
    before: Option<String>,
    start_seq: Option<u64>,
    end_seq: Option<u64>,
    limit: Option<u32>,
) -> Reply {
    let s = live(hub, &session_id)?;
    let effective_limit = limit.map_or(crate::session::PAGE_DEFAULT, |l| {
        (l as usize).clamp(1, crate::session::PAGE_MAX)
    });

    if let Some(before_id) = before {
        // A real anchor must be either absent from all residents or a single
        // history message. An alias is never interpreted as a real ID.
        let position = |st: &SessionState, disk: &[Message]| -> Result<Option<usize>, ApiError> {
            if !same_live(hub, &s, st) || !page_disjoint(st, disk) {
                return Err(MESSAGE_GONE.into());
            }
            if parse_anchor(&before_id).is_some() {
                return Ok(None);
            }
            match st.unique_mid(&before_id) {
                Some(MidLocation::Message(i)) => Ok(Some(i)),
                Some(MidLocation::Absent) => Ok(None),
                _ => Err(MESSAGE_GONE.into()),
            }
        };
        let (window, base, index, candidate) = {
            let st = s.lock();
            let index = position(&st, &[])?;
            let candidate = index
                .filter(|&i| i > 0 && st.window_start_seq > 0)
                .map(|i| {
                    let (msgs, _) = crate::session::page(&st.messages, i, limit);
                    ResidentPage::capture(i - msgs.len(), &msgs)
                });
            (st.window_start_seq, st.text_base.clone(), index, candidate)
        };
        let (msgs, start, end) = match index {
            Some(i) if i > 0 || window == 0 => {
                if let Some(page) = &candidate {
                    page.prove(&hub.store, &session_id, window, Some(&before_id))
                        .await?;
                } else if !prefix_clear(&hub.store, &session_id, window, vec![before_id.clone()])
                    .await
                {
                    return Err(MESSAGE_GONE.into());
                }
                let st = s.lock();
                if st.window_start_seq != window
                    || !Arc::ptr_eq(&st.text_base, &base)
                    || position(&st, &[])? != index
                {
                    return Err(MESSAGE_GONE.into());
                }
                let end = window.checked_add(i as u64).ok_or(MESSAGE_GONE)?;
                let (msgs, _) = crate::session::page(&st.messages, i, limit);
                if candidate.is_some_and(|page| !page.matches(i - msgs.len(), &msgs)) {
                    return Err(MESSAGE_GONE.into());
                }
                let start = end.checked_sub(msgs.len() as u64).ok_or(MESSAGE_GONE)?;
                (msgs, start, end)
            }
            _ => {
                if window == 0 {
                    return Err(MESSAGE_GONE.into());
                }
                let first = index == Some(0);
                let store = hub.store.clone();
                let sid = session_id.clone();
                let bid = before_id.clone();
                let page = tokio::task::spawn_blocking(move || {
                    let seq = if first {
                        store
                            .check_prefix(&sid, window, vec![bid.clone()])
                            .map_err(|_| MESSAGE_GONE)?;
                        window
                    } else {
                        disk_anchor(&store, &sid, &bid, window)?
                    };
                    store
                        .load_messages_before(
                            &sid,
                            seq,
                            effective_limit,
                            crate::session::PAGE_BYTES,
                            window,
                        )
                        .map_err(|_| MESSAGE_GONE)
                })
                .await
                .map_err(|_| MESSAGE_GONE)??;
                let st = s.lock();
                if st.window_start_seq != window
                    || !Arc::ptr_eq(&st.text_base, &base)
                    || position(&st, &page.0)? != index
                {
                    return Err(MESSAGE_GONE.into());
                }
                page
            }
        };
        return Ok(json!({
            "messages": msgs,
            "more_before": start > 0,
            "start_seq": start,
            "end_seq": end,
        }));
    }

    if start_seq.is_none() && end_seq.is_none() {
        return Err("Missing `before` or `start_seq`/`end_seq`.".into());
    }
    enum RangePlan {
        Ready(Vec<Message>, u64, u64),
        Memory {
            req_start: u64,
            end_idx: usize,
            window: u64,
            base: Arc<crate::store::TextBase>,
            page: ResidentPage,
        },
        DiskAndMem {
            req_start: u64,
            disk_end: u64,
            window: u64,
            base: Arc<crate::store::TextBase>,
            ids: Vec<String>,
        },
    }
    let plan = {
        let st = s.lock();
        if !same_live(hub, &s, &st) || !page_disjoint(&st, &[]) {
            return Err(MESSAGE_GONE.into());
        }
        let total = st
            .window_start_seq
            .checked_add(st.messages.len() as u64)
            .ok_or(MESSAGE_GONE)?;
        let req_start = start_seq.unwrap_or(0).min(total);
        let req_end = end_seq.unwrap_or(total).min(total);
        if req_start >= req_end {
            RangePlan::Ready(Vec::new(), req_start, req_start)
        } else {
            let capped_end = req_end.min(req_start.saturating_add(effective_limit as u64));
            if req_start >= st.window_start_seq {
                let start_idx = (req_start - st.window_start_seq) as usize;
                let end_idx = (capped_end - st.window_start_seq) as usize;
                let msgs = crate::session::page_forward(&st.messages, start_idx, end_idx, limit);
                if st.window_start_seq == 0 {
                    let actual_end = req_start
                        .checked_add(msgs.len() as u64)
                        .ok_or(MESSAGE_GONE)?;
                    RangePlan::Ready(msgs, req_start, actual_end)
                } else {
                    RangePlan::Memory {
                        req_start,
                        end_idx,
                        window: st.window_start_seq,
                        base: st.text_base.clone(),
                        page: ResidentPage::capture(start_idx, &msgs),
                    }
                }
            } else {
                let disk_end = capped_end.min(st.window_start_seq);
                let mem_take = capped_end.saturating_sub(st.window_start_seq) as usize;
                let ids = st.messages[..mem_take]
                    .iter()
                    .map(|m| m.id.clone())
                    .collect();
                RangePlan::DiskAndMem {
                    req_start,
                    disk_end,
                    window: st.window_start_seq,
                    base: st.text_base.clone(),
                    ids,
                }
            }
        }
    };
    let (msgs, actual_start, actual_end) = match plan {
        RangePlan::Ready(msgs, start, end) => (msgs, start, end),
        RangePlan::Memory {
            req_start,
            end_idx,
            window,
            base,
            page,
        } => {
            page.prove(&hub.store, &session_id, window, None).await?;
            let st = s.lock();
            if !same_live(hub, &s, &st)
                || st.window_start_seq != window
                || !Arc::ptr_eq(&st.text_base, &base)
                || !page_disjoint(&st, &[])
                || end_idx > st.messages.len()
            {
                return Err(MESSAGE_GONE.into());
            }
            let start_idx = (req_start - window) as usize;
            let msgs = crate::session::page_forward(&st.messages, start_idx, end_idx, limit);
            if !page.matches(start_idx, &msgs) {
                return Err(MESSAGE_GONE.into());
            }
            let end = req_start
                .checked_add(msgs.len() as u64)
                .ok_or(MESSAGE_GONE)?;
            (msgs, req_start, end)
        }
        RangePlan::DiskAndMem {
            req_start,
            disk_end,
            window,
            base,
            ids,
        } => {
            let store = hub.store.clone();
            let sid = session_id.clone();
            let mut combined = tokio::task::spawn_blocking(move || {
                store.load_display_range(&sid, req_start, disk_end, window)
            })
            .await
            .map_err(|_| MESSAGE_GONE)?
            .map_err(|_| MESSAGE_GONE)?;
            let disk_len = combined.len();
            if disk_end.checked_sub(req_start) != Some(disk_len as u64) {
                return Err(MESSAGE_GONE.into());
            }
            // Preserve the count-capped tail as a race fence across both reads.
            // Only the rows that fit the merged page are prefix candidates.
            let append_tail = |disk: &mut Vec<Message>| -> Result<(), ApiError> {
                let st = s.lock();
                if !same_live(hub, &s, &st)
                    || st.window_start_seq != window
                    || !Arc::ptr_eq(&st.text_base, &base)
                    || !page_disjoint(&st, disk)
                {
                    return Err(MESSAGE_GONE.into());
                }
                let tail = st.messages.get(..ids.len()).ok_or(MESSAGE_GONE)?;
                if !tail.iter().map(|m| &m.id).eq(&ids) {
                    return Err(MESSAGE_GONE.into());
                }
                disk.extend_from_slice(tail);
                Ok(())
            };
            append_tail(&mut combined)?;
            let mut msgs = crate::session::page_forward(&combined, 0, combined.len(), limit);
            if msgs.len() > disk_len {
                if disk_end != window {
                    return Err(MESSAGE_GONE.into());
                }
                let page = ResidentPage::capture(0, &msgs[disk_len..]);
                drop(msgs);
                combined.truncate(disk_len);
                page.prove(&hub.store, &session_id, window, None).await?;
                append_tail(&mut combined)?;
                msgs = crate::session::page_forward(&combined, 0, combined.len(), limit);
                if !page.matches(0, msgs.get(disk_len..).ok_or(MESSAGE_GONE)?) {
                    return Err(MESSAGE_GONE.into());
                }
            }
            let actual_end = req_start
                .checked_add(msgs.len() as u64)
                .ok_or(MESSAGE_GONE)?;
            (msgs, req_start, actual_end)
        }
    };
    Ok(json!({
        "messages": msgs,
        "more_before": actual_start > 0,
        "start_seq": actual_start,
        "end_seq": actual_end,
    }))
}

fn attachment_error(error: Failure) -> ApiError {
    match error {
        Failure::Missing => ApiError::coded("attachment_missing", error.message()),
        Failure::Damaged => ApiError::coded("attachment_damaged", error.message()),
        _ => error.message().into(),
    }
}

fn is_prompt(m: &Message) -> bool {
    m.role == Role::User && m.source == MessageSource::Human
}

pub(crate) fn can_restore(conn: &Conn) -> bool {
    !conn.kill.is_cancelled() && !conn.lock().readonly
}

fn projected_slot(image: &ImageData) -> bool {
    image.is_stub() && image.id.is_none() && image.size.is_none()
}

async fn projected_unavailable(store: &crate::store::Store, image: &ImageData) -> bool {
    if !projected_slot(image) {
        return false;
    }
    let store = store.clone();
    let check = tokio::task::spawn_blocking(move || store.reference_lease());
    !matches!(check.await, Ok(Ok(true)))
}

pub(crate) fn editable(hub: &Hub, s: &Arc<Session>, st: &SessionState) -> Result<(), ApiError> {
    if !same_live(hub, s, st)
        || !hub
            .loadable_session(&s.id)?
            .is_some_and(|now| Arc::ptr_eq(&now, s))
    {
        return Err("Session is no longer available.".into());
    }
    if st.text_base.conflicted() {
        return Err(crate::ops::SAVE_CONFLICT.into());
    }
    Ok(())
}

fn same_live(hub: &Hub, s: &Arc<Session>, st: &SessionState) -> bool {
    !st.closed
        && !hub.shutdown.is_cancelled()
        && hub.session(&s.id).is_some_and(|now| Arc::ptr_eq(&now, s))
}

const IMAGE_GONE: &str = "Image not found (the message may have been removed).";

#[derive(PartialEq)]
enum BoundRow {
    Message(u64, usize),
    Queued(u64, usize),
    Stored(Option<u64>, u64),
}

/// A live disk tail can be a stale mirror. Prove exactly one source across
/// the prefix and the residents, then project just the requested binding
/// while the resident position (including absence) is still locked.
async fn bound_message<T>(
    hub: &Hub,
    session: Option<&Arc<Session>>,
    sid: &str,
    mid: &str,
    select: impl FnOnce(BoundRow, &Message, Option<&SessionState>) -> Option<T>,
) -> Option<T> {
    if !crate::store::valid_id(mid) {
        return None;
    }
    let window = if let Some(s) = session {
        let (window, location) = {
            let st = s.lock();
            if !same_live(hub, s, &st) {
                return None;
            }
            (st.window_start_seq, st.unique_mid(mid)?)
        };
        if location != MidLocation::Absent {
            if !prefix_clear(&hub.store, sid, window, vec![mid.to_owned()]).await {
                return None;
            }
            let st = s.lock();
            if !same_live(hub, s, &st)
                || st.window_start_seq != window
                || st.unique_mid(mid)? != location
            {
                return None;
            }
            return match location {
                MidLocation::Message(i) => {
                    select(BoundRow::Message(window, i), &st.messages[i], Some(&st))
                }
                MidLocation::Queued(i) => {
                    select(BoundRow::Queued(window, i), &st.queue[i], Some(&st))
                }
                MidLocation::Absent => None,
            };
        }
        if window == 0 {
            return None;
        }
        Some(window)
    } else {
        None
    };
    let store = hub.store.clone();
    let (session_id, message_id) = (sid.to_owned(), mid.to_owned());
    let (seq, message) =
        tokio::task::spawn_blocking(move || store.load_bound(&session_id, &message_id, window))
            .await
            .ok()?
            .ok()??;
    let row = BoundRow::Stored(window, seq);
    if let Some(s) = session {
        let st = s.lock();
        if !same_live(hub, s, &st)
            || Some(st.window_start_seq) != window
            || st.unique_mid(mid)? != MidLocation::Absent
        {
            return None;
        }
        select(row, &message, Some(&st))
    } else if hub.session(sid).is_none() && !hub.shutdown.is_cancelled() {
        select(row, &message, None)
    } else {
        None
    }
}

#[derive(PartialEq)]
enum BoundSlot {
    Image(Option<String>),
    Goal,
    Tool(usize, String, String),
}

#[derive(PartialEq)]
struct ImageLocation {
    row: BoundRow,
    role: Role,
    source: MessageSource,
    slot: BoundSlot,
}

/// Goal images and tool output can be bound to a message too, but never to the depot.
fn bound_image(row: BoundRow, m: &Message, id: &str) -> Option<(ImageLocation, ImageData, bool)> {
    let image = m.image(id)?;
    let slot = if let Some((_, i, n)) = ref_proto::parse_image_id(id) {
        match m.parts.get(i)? {
            Part::Image { name, .. } => {
                if image.is_stub() && ref_proto::image_id(&m.id, i, n) != id {
                    return None;
                }
                BoundSlot::Image(name.clone())
            }
            Part::Tool { call_id, name, .. } => BoundSlot::Tool(i, call_id.clone(), name.clone()),
            _ => return None,
        }
    } else {
        BoundSlot::Goal
    };
    let prompt = is_prompt(m) && matches!(slot, BoundSlot::Image(_));
    if !prompt && image.is_stub() {
        return None;
    }
    let location = ImageLocation {
        row,
        role: m.role,
        source: m.source.clone(),
        slot,
    };
    Some((location, image.clone(), prompt))
}

async fn image_binding(
    hub: &Hub,
    session: Option<&Arc<Session>>,
    sid: &str,
    mid: &str,
    id: &str,
) -> Result<(ImageLocation, ImageData, bool), ApiError> {
    bound_message(hub, session, sid, mid, |row, m, _| bound_image(row, m, id))
        .await
        .ok_or_else(|| IMAGE_GONE.into())
}

/// Stored images and on-demand previews have separate authorization and lookup rules.
async fn get_image(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    session_id: String,
    image_id: String,
) -> Reply {
    if let Some((mid, part, digest)) = ref_proto::parse_markdown_image_id(&image_id) {
        if conn.lock().readonly {
            return Err(ApiError::coded(
                ref_proto::ERR_READ_ONLY,
                "This connection is read-only (observer mode).",
            ));
        }
        let image = crate::markdown_preview::get(hub, conn, &session_id, mid, part, digest).await?;
        return Ok(json!({ "image": image }));
    }
    if ref_proto::parse_image_id(&image_id).is_none()
        && ref_proto::parse_goal_image_id(&image_id).is_none()
    {
        return Err(crate::markdown_preview::PreviewError::Unbound.into());
    }
    let observer = conn.lock().readonly;
    let session = hub.session(&session_id);
    if observer && session.is_none() {
        return Err(IMAGE_GONE.into());
    }
    let mid = ref_proto::image_message_id(&image_id).ok_or(IMAGE_GONE)?;
    let lookup = || image_binding(hub, session.as_ref(), &session_id, mid, &image_id);
    let binding = lookup().await?;
    let (_, image, prompt) = &binding;
    let uploaded = *prompt && image.is_stub();
    let resolved = if !*prompt {
        None
    } else if projected_unavailable(&hub.store, image).await {
        Some(Err(Failure::Unavailable))
    } else {
        Some(attachments::resolve(hub.store.clone(), image.clone(), observer).await)
    };
    #[cfg(test)]
    crate::hub::tests::pause_at("image-resolved");
    // Compare the original slot, not normalized outbound bytes. Invalidation
    // wins over both successful resolution and missing/damaged diagnostics.
    if lookup().await? != binding {
        return Err(IMAGE_GONE.into());
    }
    if conn.kill.is_cancelled() || hub.shutdown.is_cancelled() || conn.lock().readonly != observer {
        return Err(IMAGE_GONE.into());
    }
    let image = match resolved {
        Some(result) => result.map_err(attachment_error)?,
        None => {
            let (_, original, _) = binding;
            ImageData::new(original.mime, original.data)
        }
    };
    if uploaded {
        let resource = if observer {
            "observer-v1"
        } else {
            "original-v1"
        };
        return Ok(json!({ "image": image, "resource": resource }));
    }
    Ok(json!({ "image": image }))
}

const TOOL_GONE: &str = "Tool call not found (the message may have been removed).";

fn find_tool_part<'a>(msg: &'a Message, call_id: &str) -> Option<(usize, &'a Part)> {
    let mut matches = msg
        .parts
        .iter()
        .enumerate()
        .filter(|(_, p)| matches!(p, Part::Tool { call_id: id, .. } if id == call_id));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

async fn goal_binding(
    hub: &Arc<Hub>,
    s: &Arc<Session>,
    mid: &str,
    call_id: &str,
) -> Result<(ImageLocation, Arc<ref_config::Config>, String, Part), ApiError> {
    bound_message(hub, Some(s), &s.id, mid, |row, m, st| {
        let st = st?;
        if matches!(row, BoundRow::Queued(..)) || m.role != Role::Assistant {
            return None;
        }
        let (i, part) = find_tool_part(m, call_id)?;
        let Part::Tool { name, .. } = part else {
            return None;
        };
        let slot = BoundSlot::Tool(i, call_id.into(), name.clone());
        let location = ImageLocation {
            row,
            role: m.role,
            source: m.source.clone(),
            slot,
        };
        Some((
            location,
            st.cfg.clone(),
            st.info.agent.clone(),
            part.clone(),
        ))
    })
    .await
    .ok_or_else(|| TOOL_GONE.into())
}

/// Reads a goal file recorded in a completed `create_session` / `resume_session` tool call.
async fn get_goal_file(
    hub: &Arc<Hub>,
    session_id: String,
    message_id: String,
    call_id: String,
    path: String,
) -> Reply {
    let s = live(hub, &session_id)?;
    let lookup = || goal_binding(hub, &s, &message_id, &call_id);
    let (location, cfg, agent, part) = lookup().await?;
    let allowed =
        crate::peers::bound_goal_files(&part).is_some_and(|files| files.contains(&path.as_str()));
    if !allowed {
        return Err(format!("Path is not a goal file of this tool call: {path}").into());
    }
    if cfg.permission_for(&agent, "read", &path) != ref_config::Action::Allow {
        return Err(format!("Preview blocked by `read` permission: {path}").into());
    }
    let requested = path.clone();
    let result = tokio::task::spawn_blocking(move || crate::goal::read_preview(&requested)).await;
    #[cfg(test)]
    crate::hub::tests::pause_at("goal-read");
    let (now, current_cfg, current_agent, current_part) = lookup().await?;
    if location != now
        || !Arc::ptr_eq(&cfg, &current_cfg)
        || agent != current_agent
        || !matches!((serde_json::to_vec(&part), serde_json::to_vec(&current_part)),
            (Ok(a), Ok(b)) if a == b)
        || !crate::peers::bound_goal_files(&current_part)
            .is_some_and(|files| files.contains(&path.as_str()))
        || current_cfg.permission_for(&current_agent, "read", &path) != ref_config::Action::Allow
    {
        return Err(TOOL_GONE.into());
    }
    let content = result.map_err(|_| TOOL_GONE)??;
    Ok(json!({ "file": content }))
}

/// Switches the agent of a live session.
fn set_agent(hub: &Arc<Hub>, session_id: String, agent: String) -> Reply {
    let s = live(hub, &session_id)?;
    #[cfg(test)]
    crate::hub::tests::pause_at("agent");
    let mut st = s.lock();
    editable(hub, &s, &st)?;
    if agent == ref_config::COMPACTION_AGENT {
        return Err(format!("Agent {agent} is internal and cannot run a session.").into());
    }
    let Some(a) = st.cfg.agents.get(&agent) else {
        return Err(format!("Unknown agent: {agent}").into());
    };
    let mut model_changed = false;
    let mut explicit_changed = false;
    if a.model.is_some() || !st.model_explicit {
        let m = st.cfg.default_model_for(&agent).unwrap_or_default();
        st.info.context = crate::models::context_keeping_used(&st.cfg, &m, st.info.context.used);
        model_changed = st.info.model != m;
        explicit_changed = st.model_explicit;
        st.info.model = m;
        st.model_explicit = false;
    }
    let old = st.info.agent.clone();
    let changed = old != agent;
    if changed || model_changed || explicit_changed {
        st.invalidate_route();
    }
    if changed {
        st.info.agent = agent;
        st.system = None;
        crate::agent_switch::switched(hub, &mut st, &old);
    }
    hub.emit_info(&st);
    let info = st.info.clone();
    drop(st);
    if changed || model_changed || explicit_changed {
        crate::ops::persist(hub, &s);
    }
    Ok(json!({ "session": info }))
}

/// Sets or cycles the model variant of a live session.
fn set_variant(hub: &Arc<Hub>, session_id: String, variant: Option<String>) -> Reply {
    let s = live(hub, &session_id)?;
    let (info, changed) = {
        let mut st = s.lock();
        editable(hub, &s, &st)?;
        let list = crate::models::variants(&st.cfg, &st.info.model);
        let next = match variant {
            Some(v) if v.is_empty() => None,
            Some(v) if list.contains(&v) => Some(v),
            Some(v) => {
                return Err(format!("Model {} has no variant {v}.", st.info.model.key()).into());
            }
            None => crate::models::next_variant(&list, st.info.model.variant.as_deref()),
        };
        let changed = st.info.model.variant != next;
        if changed {
            st.invalidate_route();
        }
        st.info.model.variant = next;
        hub.emit_info(&st);
        (st.info.clone(), changed)
    };
    if changed {
        crate::ops::persist(hub, &s);
    }
    Ok(json!({ "session": info }))
}

const RESTORE_ENVELOPE: usize = 128;

/// Count the escaped JSON, including the original images, without allocating a second
/// serialized copy. Reserve room for the response envelope in a 64 MiB message.
fn check_restore_size(value: &Value) -> Result<(), Failure> {
    struct Budget(usize);
    impl std::io::Write for Budget {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(buf.len())
                .ok_or_else(|| std::io::Error::other("response too large"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Budget((64 << 20) - RESTORE_ENVELOPE), value).map_err(|_| Failure::Limit)
}

async fn restore_prompt(hub: &Hub, m: &Message, queued: bool) -> Result<Value, Failure> {
    let text = if queued || is_prompt(m) {
        m.raw_text()
    } else {
        String::new()
    };
    let mut images = if is_prompt(m) || queued {
        m.prompt_images()
    } else {
        Vec::new()
    };
    let referenced = images.iter().any(|item| item.image.is_stub());
    if is_prompt(m) {
        if let Some(item) = images.iter().find(|item| projected_slot(&item.image))
            && projected_unavailable(&hub.store, &item.image).await
        {
            return Err(Failure::Unavailable);
        }
        images = attachments::restore(hub.store.clone(), images).await?;
    } else if referenced {
        return Err(Failure::Unavailable);
    }
    let mut reply = json!({ "text": text, "images": images });
    if queued {
        reply["removed"] = Value::Bool(true);
    }
    check_restore_size(&reply)?;
    Ok(reply)
}

fn check_restore_authority(conn: &Conn, st: &SessionState) -> Result<(), ApiError> {
    if !can_restore(conn) {
        return Err(attachment_error(Failure::Unavailable));
    }
    if st.text_base.conflicted() {
        return Err(crate::ops::SAVE_CONFLICT.into());
    }
    Ok(())
}

fn unique_queued<'a>(st: &'a SessionState, id: &str) -> Result<Option<&'a Message>, ApiError> {
    match st.unique_mid(id) {
        Some(MidLocation::Queued(i)) => Ok(Some(&st.queue[i])),
        Some(MidLocation::Message(_) | MidLocation::Absent) => Ok(None),
        None => Err(attachment_error(Failure::Unavailable)),
    }
}

async fn remove_queued(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    session_id: &str,
    message_id: &str,
) -> Reply {
    let s = live(hub, session_id)?;
    let (window, expected) = {
        let st = s.lock();
        check_restore_authority(conn, &st)?;
        if !same_live(hub, &s, &st) {
            return Err(attachment_error(Failure::Unavailable));
        }
        editable(hub, &s, &st)?;
        (
            st.window_start_seq,
            unique_queued(&st, message_id)?.cloned(),
        )
    };
    let Some(expected) = expected else {
        return Ok(json!({ "removed": false }));
    };
    let clear = || prefix_clear(&hub.store, session_id, window, vec![message_id.to_owned()]);
    if !clear().await {
        return Err(attachment_error(Failure::Unavailable));
    }
    {
        let st = s.lock();
        check_restore_authority(conn, &st)?;
        if !same_live(hub, &s, &st)
            || st.window_start_seq != window
            || !unique_queued(&st, message_id)?
                .is_some_and(|m| crate::engine::same_prompt(m, &expected))
        {
            return Ok(json!({ "removed": false }));
        }
        editable(hub, &s, &st)?;
    }
    let restored = restore_prompt(hub, &expected, true).await;
    #[cfg(test)]
    crate::hub::tests::pause_at("queue-restored");
    if !clear().await {
        return Err(attachment_error(Failure::Unavailable));
    }
    if restored.is_ok() && crate::engine::remove_queued(hub, conn, &s, &expected, window).is_some()
    {
        return restored.map_err(attachment_error);
    }
    let st = s.lock();
    check_restore_authority(conn, &st)?;
    if !same_live(hub, &s, &st) || st.window_start_seq != window {
        return Ok(json!({ "removed": false }));
    }
    editable(hub, &s, &st)?;
    if let Err(error) = restored
        && let Some(current) = unique_queued(&st, message_id)?
        && crate::engine::same_prompt(current, &expected)
    {
        return Err(attachment_error(error));
    }
    Ok(json!({ "removed": false }))
}

const UNDO_CHANGED: &str = "The conversation changed. Please retry undo.";
const MESSAGE_GONE: &str = "That message is no longer in the conversation.";
pub(crate) const HISTORY_BARRIER: &str =
    "历史记录损坏或消息标识冲突，原记录已保留。模型只使用隔离点之后的上下文，较早文字可翻阅。";

fn undo_index(messages: &[Message], id: Option<&str>) -> Option<usize> {
    match id {
        Some(id) => messages.iter().rposition(|m| m.id == id),
        None => messages.iter().rposition(is_prompt),
    }
}

fn is_summary(m: &Message) -> bool {
    m.role == Role::User && m.source == MessageSource::Compaction
}

/// Locate the epoch using the index, but accept only the physical, consecutive
/// suffix proved by the strict read. Missing attachments are not corrupt rows.
fn undo_prefix(
    store: &crate::store::Store,
    sid: &str,
    window_start: u64,
    previous_epoch: bool,
    mid: Option<&str>,
) -> Result<(u64, u64, crate::store::StrictRange), String> {
    let target = if previous_epoch {
        window_start
    } else {
        let seq = match mid {
            Some(id) => store.message_seq(sid, id, Some(window_start)),
            None => store.last_human_seq_before(sid, window_start),
        };
        let missing = if mid.is_some() {
            MESSAGE_GONE
        } else {
            "Nothing to undo."
        };
        seq.map_err(|_| UNDO_CHANGED)?
            .filter(|&seq| seq < window_start)
            .ok_or(missing)?
    };
    let epoch = store
        .compaction_seq_before(sid, target)
        .map_err(|_| UNDO_CHANGED)?;
    let range = store
        .load_messages_range_strict(sid, epoch, window_start)
        .map_err(|_| UNDO_CHANGED)?;
    let start = range.writable_start;
    if epoch > start || start > target || window_start - start != range.messages.len() as u64 {
        return Err(UNDO_CHANGED.into());
    }
    if (epoch != 0 && range.first_summary != Some(true))
        || (start > epoch) != range.dup_anchor.is_some()
        || range
            .dup_anchor
            .as_ref()
            .is_some_and(|m| parse_anchor(&m.id) != start.checked_sub(1))
    {
        return Err(UNDO_CHANGED.into());
    }
    let i = usize::try_from(target - start).map_err(|_| UNDO_CHANGED)?;
    if !previous_epoch && undo_index(&range.messages, mid) != Some(i) {
        return Err(UNDO_CHANGED.into());
    }
    if range.messages[..i]
        .iter()
        .enumerate()
        .any(|(index, m)| is_summary(m) && (index != 0 || start != epoch))
    {
        return Err(UNDO_CHANGED.into());
    }
    Ok((epoch, target, range))
}

struct UndoSnapshot {
    window: u64,
    barrier: bool,
    floor: u64,
    base: Arc<crate::store::TextBase>,
    anchor: Option<String>,
    ids: Vec<String>,
    current: Option<(usize, Message)>,
    run: Option<u64>,
    last_run: Option<u64>,
}

impl UndoSnapshot {
    fn capture(st: &SessionState, mid: Option<&str>) -> Result<Self, ApiError> {
        if !st.queue.is_empty() {
            return Err("Process or remove queued messages before undo.".into());
        }
        if mid.is_some_and(|id| st.unique_mid(id).is_none()) {
            return Err(MESSAGE_GONE.into());
        }
        if !page_disjoint(st, &[])
            || st.history_barrier != st.dup_anchor.is_some()
            || st.dup_anchor.as_ref().is_some_and(|m| {
                st.window_start_seq == 0
                    || parse_anchor(&m.id) != st.window_start_seq.checked_sub(1)
            })
        {
            return Err(UNDO_CHANGED.into());
        }
        let index = undo_index(&st.messages, mid);
        let window = st.window_start_seq;
        if index.is_none() && (window == 0 || st.history_barrier) {
            let missing = if mid.is_some() {
                MESSAGE_GONE
            } else {
                "Nothing to undo."
            };
            return Err(missing.into());
        }
        let floor = st.text_base.floor();
        if let Some(i) = index
            && window.checked_add(i as u64).ok_or(UNDO_CHANGED)? < floor
        {
            return Err(attachment_error(Failure::Unavailable));
        }
        let ids = st.messages.iter().map(|m| m.id.clone()).collect();
        Ok(Self {
            window,
            barrier: st.history_barrier,
            floor,
            base: st.text_base.clone(),
            anchor: st.dup_anchor.as_ref().map(|m| m.id.clone()),
            ids,
            current: index.map(|i| (i, st.messages[i].clone())),
            run: st.run.as_ref().map(|r| r.id),
            last_run: st.last_run_id,
        })
    }

    fn unchanged(&self, st: &SessionState, mid: Option<&str>, removed: Option<&str>) -> bool {
        if !st.queue.is_empty()
            || st.last_run_id != self.last_run
            || st.window_start_seq != self.window
            || st.history_barrier != self.barrier
            || st.text_base.floor() != self.floor
            || !Arc::ptr_eq(&self.base, &st.text_base)
            || st.dup_anchor.as_ref().map(|m| &m.id) != self.anchor.as_ref()
        {
            return false;
        }
        let expected = if st.messages.len() == self.ids.len() {
            &self.ids[..]
        } else if let Some((last, rest)) = self.ids.split_last()
            && removed == Some(last.as_str())
        {
            rest
        } else {
            return false;
        };
        if !st.messages.iter().map(|m| &m.id).eq(expected) {
            return false;
        }
        let index = undo_index(&st.messages, mid);
        match &self.current {
            Some((i, target)) => {
                index == Some(*i) && crate::engine::same_prompt(&st.messages[*i], target)
            }
            None => index.is_none(),
        }
    }
}

/// Drop a verified tail. A failed recovery must not stop the run or widen the window.
async fn undo(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    session_id: String,
    message_id: Option<String>,
) -> Reply {
    let s = live(hub, &session_id)?;
    let mid = message_id.as_deref();
    let check = |st: &SessionState| -> Result<(), ApiError> {
        check_restore_authority(conn, st)?;
        if !same_live(hub, &s, st)
            || !matches!(hub.loadable_session(&s.id), Ok(Some(now)) if Arc::ptr_eq(&s, &now))
            || crate::ops::update_held(hub, &s, st)
        {
            return Err(UNDO_CHANGED.into());
        }
        Ok(())
    };
    let snapshot = {
        let st = s.lock();
        check(&st)?;
        UndoSnapshot::capture(&st, mid)?
    };
    let window = snapshot.window;
    let check_run = || -> Result<(), ApiError> {
        let st = s.lock();
        check(&st)?;
        if !snapshot.unchanged(&st, mid, None) || st.run.as_ref().map(|r| r.id) != snapshot.run {
            return Err(UNDO_CHANGED.into());
        }
        Ok(())
    };
    // Even an explicit in-memory target can delete a different message
    // whose ID is still occupied in the frozen prefix.
    let clear = || prefix_clear(&hub.store, &session_id, window, snapshot.ids.clone());
    if !clear().await {
        return Err(UNDO_CHANGED.into());
    }
    check_run()?;
    let previous = mid.is_some() && matches!(&snapshot.current, Some((0, _)));
    let reload = window > 0 && !snapshot.barrier && (previous || snapshot.current.is_none());
    let read = || {
        let store = hub.store.clone();
        let sid = session_id.clone();
        let id = message_id.clone();
        tokio::task::spawn_blocking(move || {
            undo_prefix(&store, &sid, window, previous, id.as_deref())
        })
    };
    let prefix = if reload {
        let result = read().await;
        check_run()?;
        Some(result.map_err(|_| UNDO_CHANGED)??)
    } else {
        None
    };
    let (seq, index, target) = if let Some((_, seq, range)) = &prefix {
        if range.writable_start < snapshot.base.id_floor()
            || *seq < snapshot.base.id_floor()
            || range
                .messages
                .iter()
                .any(|m| snapshot.base.ambiguous(&m.id))
        {
            return Err(UNDO_CHANGED.into());
        }
        if *seq < snapshot.floor {
            return Err(attachment_error(Failure::Unavailable));
        }
        let mut ids: std::collections::HashSet<_> = snapshot.ids.iter().collect();
        if !range.messages.iter().all(|m| ids.insert(&m.id)) {
            return Err(UNDO_CHANGED.into());
        }
        let i = usize::try_from(seq - range.writable_start).map_err(|_| UNDO_CHANGED)?;
        let target = match &snapshot.current {
            Some((_, target)) => target,
            None => range.messages.get(i).ok_or(UNDO_CHANGED)?,
        };
        (*seq, i, target)
    } else {
        let (i, target) = snapshot.current.as_ref().ok_or(UNDO_CHANGED)?;
        (
            window.checked_add(*i as u64).ok_or(UNDO_CHANGED)?,
            *i,
            target,
        )
    };
    let restored = restore_prompt(hub, target, false).await;
    #[cfg(test)]
    crate::hub::tests::pause_at("undo-restored");
    if !clear().await {
        return Err(UNDO_CHANGED.into());
    }
    check_run()?;
    let prefix = if let Some((epoch, _, range)) = prefix {
        let (start, seal) = (range.writable_start, range.seal);
        let first_summary = range.first_summary;
        let anchor = range.dup_anchor.as_ref().map(|m| m.id.clone());
        drop(range);
        let result = read().await;
        check_run()?;
        let (next_epoch, next_seq, next) = result
            .map_err(|_| UNDO_CHANGED)?
            .map_err(|_| UNDO_CHANGED)?;
        if next_epoch != epoch
            || next_seq != seq
            || next.writable_start != start
            || next.seal != seal
            || next.first_summary != first_summary
            || next.dup_anchor.as_ref().map(|m| &m.id) != anchor.as_ref()
            || next_seq < snapshot.base.id_floor()
            || next.writable_start < snapshot.base.id_floor()
        {
            return Err(UNDO_CHANGED.into());
        }
        Some((epoch, next))
    } else {
        None
    };

    let install_window = prefix
        .as_ref()
        .map_or(window, |(_, range)| range.writable_start);
    let validate = |st: &SessionState, removed| -> Result<(), ApiError> {
        check(st)?;
        if !snapshot.unchanged(st, mid, removed)
            || seq < st.text_base.floor()
            || seq < st.text_base.id_floor()
            || install_window < st.text_base.id_floor()
        {
            return Err(UNDO_CHANGED.into());
        }
        Ok(())
    };
    let receipt = if let Some(run) = snapshot.run {
        let receipt = {
            let mut st = s.lock();
            validate(&st, None)?;
            if st.run.as_ref().map(|r| r.id) != Some(run) {
                return Err(UNDO_CHANGED.into());
            }
            if let Err(error) = &restored {
                return Err(attachment_error(*error));
            }
            crate::engine::abort_for_undo_locked(hub, &s, &mut st, run).ok_or(UNDO_CHANGED)?
        };
        if !crate::engine::wait_idle(&s, crate::ops::SESSION_STOP_WAIT).await {
            check(&s.lock())?;
            return Err("The session did not stop in time.".into());
        }
        Some(receipt)
    } else {
        None
    };
    let reply = {
        let mut st = s.lock();
        let removed = receipt.as_ref().and_then(|r| r.get()).map(String::as_str);
        validate(&st, removed)?;
        if st.run.is_some() {
            return Err(UNDO_CHANGED.into());
        }
        let reply = restored.map_err(attachment_error)?;
        let changed_window = prefix.is_some();
        if let Some((epoch, range)) = prefix {
            // The target is in this prefix or exactly the first live message.
            st.messages = range.messages;
            st.window_start_seq = range.writable_start;
            st.history_barrier = range.writable_start > epoch;
            st.dup_anchor = range.dup_anchor;
            st.fresh_goal_text = None;
        } else if let Some((_, _, candidate, _)) = &st.fresh_goal_text
            && st.messages[index..].iter().any(|m| &m.id == candidate)
        {
            st.fresh_goal_text = None;
        }
        st.messages.truncate(index);
        crate::agent_switch::truncated(&mut st);
        st.info.updated_at = ref_proto::now_ms();
        hub.emit(&s.id, st.reset_event());
        if changed_window && st.history_barrier {
            hub.emit(
                &s.id,
                ref_proto::SessionEvent::Error {
                    text: HISTORY_BARRIER.into(),
                },
            );
        }
        hub.emit_info(&st);
        crate::ops::persist_locked(hub, &s, &st, false);
        reply
    };
    Ok(reply)
}

/// Writes the session as Markdown to `path` (relative to its working directory, expanding `~`).
async fn export(hub: &Arc<Hub>, session_id: String, path: String) -> Reply {
    let s = crate::ops::get_or_load(hub, &session_id).await?;
    let (info, window_start, mem_messages) = {
        let st = s.lock();
        (st.info.clone(), st.window_start_seq, st.messages.clone())
    };
    let messages = if window_start > 0 {
        let store = hub.store.clone();
        let sid = session_id.clone();
        let mut prefix =
            tokio::task::spawn_blocking(move || store.load_messages_range(&sid, 0, window_start))
                .await
                .map_err(|e| e.to_string())??;
        prefix.extend(mem_messages);
        prefix
    } else {
        mem_messages
    };
    let home = hub
        .opts
        .sandbox_cwd
        .clone()
        .or_else(|| hub.opts.home.clone());
    let p = crate::util::expand_home(path.trim(), home.as_deref());
    let p = Path::new(&info.cwd).join(p);
    let md = export_markdown(&info, &messages);
    std::fs::write(&p, md).map_err(|e| format!("Cannot write {}: {e}", p.display()))?;
    Ok(json!({ "path": p.to_string_lossy() }))
}

const BUSY_CWD: &str = "The session is busy; wait for it or interrupt it (esc esc) before changing the working directory.";

/// `/cd`: switch the session to another directory, reminding the model if the session already has messages.
async fn set_cwd(hub: &Arc<Hub>, s: &Arc<Session>, path: &str) -> Result<(), ApiError> {
    let path = path.trim();
    if path.is_empty() {
        return Err("Usage: /cd <directory>".into());
    }
    let (before, busy) = {
        let st = s.lock();
        editable(hub, s, &st)?;
        (crate::ops::ticket(s, &st), st.run.is_some())
    };
    let old = &before.cwd;
    if busy {
        return Err(BUSY_CWD.into());
    }
    let home = hub.opts.home.clone().or_else(dirs::home_dir);
    let p = crate::util::expand_home(path, home.as_deref());
    let p = Path::new(old).join(p);
    let new = crate::ops::validate_cwd(&hub.effective_cwd(&p.to_string_lossy()))?;
    if &new == old {
        return Ok(());
    }
    // Instructions (AGENTS.md), skills and project config depend on the directory.
    let cfg = crate::ops::load_config(hub, &new).await?;
    {
        let mut st = s.lock();
        crate::ops::check_reload(hub, s, &st, &before)?;
        if st.run.is_some() {
            return Err(BUSY_CWD.into());
        }
        st.info.cwd = new.clone();
        let (info_changed, _) = crate::ops::apply_reloaded_config(hub, &mut st, cfg);
        hub.mcp.start_servers(&st.cfg);
        if !info_changed {
            hub.emit_info(&st);
        }
        // Shell outputs and compaction summaries also reference the old directory.
        let has_older_history = st.window_start_seq > 0;
        let has_non_harness = st.messages.iter().any(|m| {
            m.role == Role::Assistant
                || !matches!(
                    m.source,
                    MessageSource::Reminder | MessageSource::Instructions { .. }
                )
        });
        if has_older_history || has_non_harness {
            let text = format!(
                "{REMINDER_PREFIX} The user changed the working directory from {old} to {new}. Relative paths and commands now resolve against {new}."
            );
            let msg = user_message(MessageSource::Reminder, text, vec![]);
            crate::engine::append_only_locked(hub, s, &mut st, msg);
        }
        crate::ops::persist_locked(hub, s, &st, false);
    }
    Ok(())
}

/// `ListDirs`: the normalized absolute path, its sub-directories (links to directories included),
/// and optionally regular files, case-insensitively sorted. In mock mode `~` is the sandbox and
/// nothing outside it is listed.
async fn list_dirs(hub: &Arc<Hub>, cwd: &str, path: &str, include_files: bool) -> Reply {
    let path = path.trim();
    if path.is_empty() {
        return Err("Path is empty.".into());
    }
    let sandbox = hub.opts.sandbox_cwd.clone();
    let home = sandbox.clone().or_else(|| hub.opts.home.clone());
    let p = crate::util::expand_home(path, home.as_deref());
    let p = Path::new(cwd).join(p);
    tokio::task::spawn_blocking(move || {
        let dir = crate::ops::validate_cwd(&p.to_string_lossy())?;
        if sandbox.is_some_and(|root| !Path::new(&dir).starts_with(root)) {
            return Err(format!("{dir} is outside the mock workspace.").into());
        }
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| ApiError::from(format!("Cannot read directory {dir}: {e}")))?;
        let (mut dirs, mut files) = dir_entries(&dir, entries, include_files);
        dirs.sort_by_key(|d| (d.to_lowercase(), d.clone()));
        files.sort_by_key(|f| (f.to_lowercase(), f.clone()));
        Ok(json!({ "path": dir, "dirs": dirs, "files": files }))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Names of directories (and optionally files) among `entries`. Unreadable entries and names that
/// are not valid UTF-8 are skipped.
fn dir_entries(
    dir: &str,
    entries: std::fs::ReadDir,
    include_files: bool,
) -> (Vec<String>, Vec<String>) {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                tracing::debug!("ListDirs: skipping an unreadable entry of {dir}: {e}");
                continue;
            }
        };
        let path = entry.path();
        let is_dir = path.is_dir();
        let is_file = !is_dir && include_files && path.is_file();
        if !is_dir && !is_file {
            continue;
        }
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(name) => {
                tracing::debug!("ListDirs: skipping {name:?} in {dir}: not UTF-8");
                continue;
            }
        };
        if is_dir {
            dirs.push(name);
        } else {
            files.push(name);
        }
    }
    (dirs, files)
}

fn mock_binaries() -> Vec<String> {
    let set: std::collections::BTreeSet<String> = SHELL_BUILTINS
        .iter()
        .chain(MOCK_DEV_BINARIES.iter())
        .map(|s| (*s).to_string())
        .collect();
    let mut list: Vec<String> = set.into_iter().collect();
    list.sort_by_key(|b| (b.to_lowercase(), b.clone()));
    list
}

async fn list_binaries(hub: &Arc<Hub>, query: &str, limit: Option<usize>) -> Reply {
    let limit = limit
        .unwrap_or(BINARIES_DEFAULT_LIMIT)
        .clamp(1, BINARIES_MAX_LIMIT);
    if hub.opts.sandbox_cwd.is_some() {
        let matched = filter_binaries(&mock_binaries(), query, limit);
        return Ok(json!({ "binaries": matched }));
    }
    let path_os = std::env::var_os("PATH").unwrap_or_default();
    let pathext_os = if cfg!(windows) {
        std::env::var_os("PATHEXT")
    } else {
        None
    };
    let cache_key = (path_os, pathext_os);
    let cached = {
        let guard = lock(&hub.binaries_cache);
        guard.as_ref().and_then(|(cached_key, at, list)| {
            (cached_key == &cache_key && at.elapsed() < BINARIES_CACHE_TTL).then(|| list.clone())
        })
    };
    let binaries = match cached {
        Some(list) => list,
        None => {
            let (path_for_scan, pathext_for_scan) = cache_key.clone();
            let scanned = tokio::task::spawn_blocking(move || {
                collect_binaries(&path_for_scan, pathext_for_scan.as_deref())
            })
            .await
            .map_err(|e| e.to_string())?;
            let list = Arc::new(scanned);
            *lock(&hub.binaries_cache) = Some((cache_key, Instant::now(), list.clone()));
            list
        }
    };
    let query = query.to_string();
    let matched = tokio::task::spawn_blocking(move || filter_binaries(&binaries, &query, limit))
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({ "binaries": matched }))
}

/// Max command line length accepted by `complete_shell` (bytes).
const COMPLETE_SHELL_MAX_LINE_BYTES: usize = 8192;

async fn complete_shell(
    hub: &Arc<Hub>,
    conn: &Arc<Conn>,
    cwd: &str,
    line: &str,
    cursor: Option<usize>,
    limit: Option<usize>,
) -> Reply {
    if line.len() > COMPLETE_SHELL_MAX_LINE_BYTES {
        return Ok(json!({ "items": [] }));
    }
    let conn_cwd = conn.lock().cwd.clone();
    let dir = if hub.opts.sandbox_cwd.is_some() {
        hub.effective_cwd(cwd)
    } else if cwd.trim().is_empty() {
        conn_cwd
    } else {
        let home = hub.opts.home.clone().or_else(dirs::home_dir);
        let p = crate::util::expand_home(cwd.trim(), home.as_deref());
        Path::new(&conn_cwd).join(p).to_string_lossy().into_owned()
    };
    let dir = tokio::task::spawn_blocking(move || crate::ops::validate_cwd(&dir))
        .await
        .map_err(|e| e.to_string())??;
    let items = crate::shell_complete::complete_shell(hub, &dir, line, cursor, limit).await;
    Ok(json!({ "items": items }))
}

fn parse_pathext(pathext: Option<&std::ffi::OsStr>) -> Vec<String> {
    let raw = pathext
        .filter(|v| !v.is_empty())
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_else(|| DEFAULT_PATHEXT.to_string());
    let parsed: Vec<String> = raw
        .split(';')
        .map(str::trim)
        .map(|ext| ext.strip_prefix('.').unwrap_or(ext))
        .filter(|ext| !ext.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if parsed.is_empty() {
        parse_pathext(None)
    } else {
        parsed
    }
}

fn windows_binary_stem(file_name: &str, pathext: &[String]) -> Option<String> {
    let path = Path::new(file_name);
    let ext = path.extension()?.to_str()?;
    if !pathext
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(ext))
    {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    (!stem.is_empty()).then(|| stem.to_string())
}

fn is_unix_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn collect_dir_binaries(dir: &Path, pathext: &[String], windows_mode: bool) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        if file_name.is_empty() {
            continue;
        }
        if windows_mode {
            if path.metadata().is_ok_and(|m| m.is_file())
                && let Some(stem) = windows_binary_stem(&file_name, pathext)
            {
                names.push(stem);
            }
        } else if is_unix_executable(&path) {
            names.push(file_name);
        }
    }
    names.sort_by_key(|b| (b.to_lowercase(), b.clone()));
    names
}

fn collect_binaries_for_platform(
    path_env: &std::ffi::OsStr,
    pathext: Option<&std::ffi::OsStr>,
    windows_mode: bool,
) -> Vec<String> {
    let exts = if windows_mode {
        parse_pathext(pathext)
    } else {
        Vec::new()
    };
    let mut list: Vec<String> = if windows_mode {
        let mut seen: std::collections::BTreeMap<String, String> = SHELL_BUILTINS
            .iter()
            .map(|s| (s.to_lowercase(), (*s).to_string()))
            .collect();
        for dir in std::env::split_paths(path_env) {
            for stem in collect_dir_binaries(&dir, &exts, true) {
                seen.entry(stem.to_lowercase()).or_insert(stem);
            }
        }
        seen.into_values().collect()
    } else {
        let mut set: std::collections::BTreeSet<String> =
            SHELL_BUILTINS.iter().map(|s| (*s).to_string()).collect();
        for dir in std::env::split_paths(path_env) {
            set.extend(collect_dir_binaries(&dir, &exts, false));
        }
        set.into_iter().collect()
    };
    list.sort_by_key(|b| (b.to_lowercase(), b.clone()));
    list
}

fn collect_binaries(path_env: &std::ffi::OsStr, pathext: Option<&std::ffi::OsStr>) -> Vec<String> {
    collect_binaries_for_platform(path_env, pathext, cfg!(windows))
}

fn filter_binaries(all: &[String], query: &str, limit: usize) -> Vec<String> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return all.iter().take(limit).cloned().collect();
    }
    let mut prefix = Vec::new();
    let mut substring = Vec::new();
    for name in all {
        let lower = name.to_lowercase();
        if lower.starts_with(&q) {
            prefix.push(name.clone());
        } else if lower.contains(&q) {
            substring.push(name.clone());
        }
    }
    prefix.into_iter().chain(substring).take(limit).collect()
}

pub(crate) struct PromptPlan {
    pub(crate) before: crate::ops::ReloadTicket,
    pub(crate) loaded: Arc<ref_config::Config>,
    pub(crate) changed: bool,
}

/// Prepare without changing the session. Ingestion can still fail or outlive this route.
async fn reload_config(hub: &Arc<Hub>, s: &Arc<Session>) -> Result<PromptPlan, ApiError> {
    let before = {
        let st = s.lock();
        editable(hub, s, &st)?;
        crate::ops::ticket(s, &st)
    };
    let cfg = crate::ops::load_config_checked(hub, before.cwd.clone().into()).await?;
    let changed = *before.cfg != cfg;
    crate::ops::check_reload(hub, s, &s.lock(), &before)?;
    Ok(PromptPlan {
        before,
        loaded: Arc::new(cfg),
        changed,
    })
}

async fn config_info(hub: &Arc<Hub>, cwd: &str) -> Result<ServerConfigInfo, String> {
    let cfg = crate::ops::load_config(hub, cwd).await?;
    let mcp = hub.mcp.status_lines(&cfg);
    Ok(config_info_from(cfg, mcp))
}

fn config_info_from(cfg: ref_config::Config, mcp: Vec<(String, String)>) -> ServerConfigInfo {
    let agents = cfg
        .agents
        .values()
        .filter(|a| !a.hidden)
        .map(|a| AgentInfo {
            name: a.name.clone(),
            description: a
                .display_description
                .clone()
                .unwrap_or_else(|| a.description.clone()),
            model: a.model.clone().map(|mut m| {
                if m.variant.is_none() {
                    m.variant = a.variant.clone();
                }
                m
            }),
            creatable: a.creatable,
            can_spawn: a.can_spawn,
            color: a.color.clone(),
        })
        .collect();
    let mut models = Vec::new();
    for (pid, p) in &cfg.providers {
        for (mid, m) in &p.models {
            models.push(ModelInfo {
                provider: pid.clone(),
                provider_name: p.name.clone(),
                id: mid.clone(),
                name: m.name.clone(),
                context: m.context,
                output: m.output,
                images: m.images,
                reasoning: m.reasoning,
                variants: m.variants.keys().cloned().collect(),
            });
        }
    }
    let commands = cfg
        .commands
        .values()
        .map(|c| CommandInfo {
            name: c.name.clone(),
            description: c.description.clone(),
            source: "config".into(),
        })
        .collect();
    ServerConfigInfo {
        agents,
        default_agent: cfg.default_agent,
        models,
        commands,
        mcp,
        tui: cfg.tui,
        warnings: cfg.warnings,
    }
}

async fn run_shell(hub: Arc<Hub>, s: Arc<Session>, command: String) {
    let (cwd, proxy) = {
        let st = s.lock();
        if st.closed || !crate::ops::registered(&hub, &s) {
            return;
        }
        (st.info.cwd.clone(), st.cfg.proxy.clone())
    };
    let ctx = ref_tools::ToolCtx {
        cwd: cwd.into(),
        store: s.hashes.clone(),
        cancel: hub.shutdown.child_token(),
        on_output: None,
        resize_images: false,
        proxy,
    };
    #[cfg(test)]
    if command == "\0fixture-output" {
        crate::hub::tests::pause_at("shell");
        let msg = user_message(MessageSource::Shell, "result".into(), vec![]);
        crate::engine::append_only(&hub, &s, msg);
        return;
    }
    let out = ref_tools::execute(
        crate::toolset::BASH,
        json!({"command": command, "timeout": SHELL_TIMEOUT_SECS}),
        &ctx,
    )
    .await;
    let text = format!(
        "I ran this command:\n```\n$ {command}\n{}\n```",
        out.text.trim_end()
    );
    let msg = user_message(MessageSource::Shell, text, vec![]);
    crate::engine::append_only(&hub, &s, msg);
}

/// Highest numbered placeholder (`$9`) of a command template.
const MAX_POSITIONAL: usize = 9;

/// Placeholder for all arguments in a command template.
const ARGUMENTS_PLACEHOLDER: &str = "$ARGUMENTS";

/// `$ARGUMENTS`, `$1`..`$9` substitution (the last numbered placeholder takes the rest).
fn expand_template(template: &str, args: &str) -> String {
    let words: Vec<&str> = args.split_whitespace().collect();
    let max_n = (1..=MAX_POSITIONAL)
        .rev()
        .find(|n| template.contains(&format!("${n}")))
        .unwrap_or(0);
    let mut out = template.replace(ARGUMENTS_PLACEHOLDER, args.trim());
    for n in (1..=MAX_POSITIONAL).rev() {
        let key = format!("${n}");
        if !out.contains(&key) {
            continue;
        }
        let val = if n == max_n && words.len() > n {
            words[n - 1..].join(" ")
        } else {
            words.get(n - 1).copied().unwrap_or("").to_string()
        };
        out = out.replace(&key, &val);
    }
    if !template.contains(ARGUMENTS_PLACEHOLDER) && max_n == 0 && !args.trim().is_empty() {
        out = format!("{}\n\n{}", out.trim_end(), args.trim());
    }
    out
}

/// Replace ``!`cmd` `` with the command's output.
async fn expand_shell(text: &str, cwd: &str) -> String {
    let re = regex::Regex::new(r"!`([^`]+)`").expect("regex");
    let mut out = String::new();
    let mut last = 0;
    for c in re.captures_iter(text) {
        // Group 0 is the whole match; group 1 is not optional in the pattern.
        let m = c.get(0).expect("whole match");
        let cmd = &c[1];
        out.push_str(&text[last..m.start()]);
        let res = tokio::time::timeout(
            EXPAND_SHELL_TIMEOUT,
            tokio::process::Command::new(ref_tools::default_shell())
                .arg("-c")
                .arg(cmd)
                .current_dir(cwd)
                .output(),
        )
        .await;
        match res {
            Ok(Ok(o)) => {
                let mut s = String::from_utf8_lossy(&o.stdout).to_string();
                s.push_str(&String::from_utf8_lossy(&o.stderr));
                out.push_str(s.trim_end());
            }
            Ok(Err(e)) => out.push_str(&format!("(failed to run `{}`: {e})", cmd)),
            Err(_) => out.push_str(&format!("(`{}` timed out)", cmd)),
        }
        last = m.end();
    }
    out.push_str(&text[last..]);
    out
}

async fn list_files(hub: &Arc<Hub>, cwd: &str) -> Result<Arc<Vec<String>>, String> {
    if let Some((t, v)) = lock(&hub.files_cache).get(cwd)
        && t.elapsed() < FILES_CACHE_TTL
    {
        return Ok(v.clone());
    }
    let root = std::path::PathBuf::from(cwd);
    if !root.is_dir() {
        return Err(format!("Not a directory: {cwd}"));
    }
    let files = tokio::task::spawn_blocking(move || walk_files(&root))
        .await
        .map_err(|e| e.to_string())?;
    let files = Arc::new(files);
    let mut cache = lock(&hub.files_cache);
    if cache.len() > FILES_CACHE_MAX_DIRS {
        cache.clear();
    }
    cache.insert(cwd.to_string(), (Instant::now(), files.clone()));
    Ok(files)
}

/// Most entries `list_files` returns for one directory.
const MAX_LISTED_FILES: usize = 50_000;
/// How deep `list_files` looks.
const MAX_LIST_DEPTH: usize = 16;

/// Files and directories below `root` (directories end with `/`), relative to it, separated by
/// `/` on every platform. Hidden and ignored entries are left out.
fn walk_files(root: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in ignore::WalkBuilder::new(root)
        .hidden(true)
        .max_depth(Some(MAX_LIST_DEPTH))
        .build()
        .flatten()
    {
        let Ok(rel) = e.path().strip_prefix(root) else {
            continue;
        };
        let rel = crate::util::relative_slash(rel);
        if rel.is_empty() {
            continue;
        }
        if e.file_type().is_some_and(|t| t.is_dir()) {
            out.push(format!("{rel}/"));
        } else {
            out.push(rel);
        }
        if out.len() >= MAX_LISTED_FILES {
            break;
        }
    }
    out
}

/// Points per matched query character.
const SCORE_MATCH: i64 = 1;

/// Bonus when the match directly follows the previous one.
const SCORE_ADJACENT: i64 = 5;

/// Bonus for a match inside the file name (after the last `/`).
const SCORE_IN_BASENAME: i64 = 2;

/// Bonus for a match at the start of a path or after `/`, `_`, `-` or `.`.
const SCORE_BOUNDARY: i64 = 3;

/// Bonus when the file name starts with the query, or only contains it.
const SCORE_BASENAME_PREFIX: i64 = 20;
const SCORE_BASENAME_CONTAINS: i64 = 10;

/// One point is taken off per this many characters of the path.
const LENGTH_PENALTY_DIVISOR: usize = 10;

/// Fuzzy subsequence score (higher is better); None if `q` is not a subsequence of `path`.
fn fuzzy_score(path: &str, q: &str) -> Option<i64> {
    if q.is_empty() {
        return Some(-(path.len() as i64));
    }
    let p: Vec<char> = path.to_lowercase().chars().collect();
    let qc: Vec<char> = q.to_lowercase().chars().collect();
    let base_start = path
        .trim_end_matches('/')
        .rfind('/')
        .map(|i| path[..=i].chars().count())
        .unwrap_or(0);
    let mut score: i64 = 0;
    let mut pi = 0;
    let mut prev: Option<usize> = None;
    for &c in &qc {
        let mut found = None;
        while pi < p.len() {
            if p[pi] == c {
                found = Some(pi);
                pi += 1;
                break;
            }
            pi += 1;
        }
        let i = found?;
        score += SCORE_MATCH;
        if prev == Some(i.wrapping_sub(1)) {
            score += SCORE_ADJACENT;
        }
        if i >= base_start {
            score += SCORE_IN_BASENAME;
        }
        if i == 0 || matches!(p.get(i.wrapping_sub(1)), Some('/' | '_' | '-' | '.')) {
            score += SCORE_BOUNDARY;
        }
        prev = Some(i);
    }
    let base: String = p[base_start.min(p.len())..].iter().collect();
    let ql: String = qc.iter().collect();
    if base.starts_with(&ql) {
        score += SCORE_BASENAME_PREFIX;
    } else if base.contains(&ql) {
        score += SCORE_BASENAME_CONTAINS;
    }
    score -= (p.len() / LENGTH_PENALTY_DIVISOR) as i64;
    Some(score)
}

fn fuzzy_filter(files: &[String], q: &str, limit: usize) -> Vec<String> {
    let q = q.trim();
    let mut scored: Vec<(i64, &String)> = files
        .iter()
        .filter_map(|f| fuzzy_score(f, q).map(|s| (s, f)))
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.len().cmp(&b.1.len()))
            .then(a.1.cmp(b.1))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, f)| f.clone())
        .collect()
}

fn export_markdown(info: &SessionInfo, messages: &[Message]) -> String {
    let mut out = format!(
        "# {}\n\nSession `{}` (\"{}\") — agent {} — model {} — {}\n\n",
        if info.title.is_empty() {
            "Untitled session"
        } else {
            &info.title
        },
        info.id,
        info.name,
        info.agent,
        info.model.key(),
        info.cwd
    );
    for m in messages {
        let who = match (&m.role, &m.source) {
            (Role::Assistant, _) => "Assistant".to_string(),
            (Role::User, MessageSource::Human) => "User".into(),
            (Role::User, MessageSource::Peer { from_name, .. }) => {
                format!("Message from \"{from_name}\"")
            }
            (Role::User, MessageSource::Spawn { from_name, .. }) => {
                format!("Task from \"{from_name}\"")
            }
            (Role::User, MessageSource::Reminder) => "Reminder".into(),
            (Role::User, MessageSource::Compaction) => "Compaction summary".into(),
            (Role::User, MessageSource::Shell) => "User shell".into(),
            (Role::User, MessageSource::Instructions { .. }) => "Directory instructions".into(),
        };
        out.push_str(&format!("## {who} ({})\n\n", crate::util::fmt_time(m.time)));
        for p in &m.parts {
            match p {
                Part::Text { text, .. } => {
                    out.push_str(text.trim_end());
                    out.push_str("\n\n");
                }
                Part::Reasoning { text, .. } if !text.trim().is_empty() => {
                    out.push_str("<details><summary>Reasoning</summary>\n\n");
                    out.push_str(text.trim_end());
                    out.push_str("\n\n</details>\n\n");
                }
                Part::Image { name, .. } => {
                    out.push_str(&format!(
                        "[image{}]\n\n",
                        name.as_ref().map(|n| format!(": {n}")).unwrap_or_default()
                    ));
                }
                Part::Tool {
                    name,
                    purpose,
                    input,
                    state,
                    output,
                    ..
                } => {
                    let st = serde_json::to_string(state).expect("ToolState serializes");
                    out.push_str(&format!(
                        "**Tool `{name}`** — {purpose} [{}]\n\n",
                        st.trim_matches('"')
                    ));
                    out.push_str(&format!("```json\n{input:#}\n```\n\n"));
                    if let Some(o) = output {
                        out.push_str(&format!(
                            "```\n{}\n```\n\n",
                            o.trim_end().replace("```", "`\u{200b}``")
                        ));
                    }
                }
                _ => {}
            }
        }
        if let Some(e) = &m.error {
            out.push_str(&format!("> Error: {e}\n\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::tests::paused;
    use crate::ops::tests::{BUSY, PausedClose, ReloadFixture, paused_close, reload_fixture};
    use crate::ops::tests::{attach_req, fixture};
    use std::sync::mpsc;

    thread_local! {
        static CLOSE: std::cell::RefCell<Option<PausedClose>> = const { std::cell::RefCell::new(None) };
        pub(super) static INGESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static PIN_WORKER: std::cell::RefCell<Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn after_prompt_reload() {
        if let Some(close) = CLOSE.take() {
            assert!(
                close
                    .finish()
                    .is_err_and(|e| e.contains("foreground session"))
            );
        }
    }

    #[tokio::test]
    async fn reload_foreground_close_is_not_success() {
        let f = reload_fixture(true).await;
        let before = f.baseline();
        let mut work = Box::pin(handle(&f.hub, &f.conn, Request::ReloadConfig { cwd: None }));
        let close = f.reserve_during_read(&mut work).await;
        let result = work.await;
        let refused = close.finish();
        let unchanged = f.unchanged(before);
        assert!(refused.is_err_and(|e| e.contains("foreground session")));
        f.check_return();
        assert!(result.is_err_and(|e| e.message == BUSY) && unchanged);
    }

    fn prompt_req(a: &Session, images: Vec<ImageData>) -> Request {
        Request::Prompt {
            session_id: a.id.clone(),
            text: "read probe".into(),
            images,
        }
    }

    async fn prompt_close_race(running: bool, images: Vec<ImageData>) {
        let f = reload_fixture(false).await;
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        if running {
            crate::engine::start_custom_run(&f.hub, &f.a, move |_, _, _| async move {
                let _ = wait.await;
            })
            .unwrap();
            f.conn.out.drain();
        }
        let before = f.baseline();
        let mut work = Box::pin(handle(&f.hub, &f.conn, prompt_req(&f.a, images)));
        let close = f.reserve_during_read(&mut work).await;
        CLOSE.set(Some(close));
        let result = work.await;
        let consumed = CLOSE.take().is_none();
        let unchanged = f.unchanged(before);
        let _ = release.send(());
        assert!(consumed);
        f.check_return();
        assert!(result.is_err_and(|e| e.message == BUSY) && unchanged);
        assert_eq!(INGESTS.get(), 0);
        if running {
            assert!(crate::engine::wait_idle(&f.a, crate::ops::SESSION_STOP_WAIT).await);
        }
    }

    #[tokio::test]
    async fn prompt_rejected_close_cannot_admit_idle() {
        prompt_close_race(false, vec![]).await;
    }

    #[tokio::test]
    async fn prompt_rejected_close_cannot_queue() {
        prompt_close_race(true, vec![]).await;
    }

    #[tokio::test]
    async fn prompt_rejected_close_skips_image_ingest() {
        prompt_close_race(false, vec![attachments::tests::picture()]).await;
    }

    fn after_ingest(f: &ReloadFixture, images: Vec<ImageData>) -> crate::hub::tests::Paused<Reply> {
        let req = prompt_req(&f.a, images);
        let (hub, conn) = (f.hub.clone(), f.conn.clone());
        paused(
            "prompt-ingested",
            async move { handle(&hub, &conn, req).await },
        )
    }

    #[tokio::test]
    async fn prompt_late_close() {
        let f = reload_fixture(false).await;
        let before = f.baseline();
        let work = after_ingest(&f, vec![attachments::tests::picture()]);
        let close = paused_close(&f.hub, &f.a);
        let result = work.finish();
        let refused = close.finish();
        let unchanged = f.unchanged(before);
        assert!(refused.is_err_and(|e| e.contains("foreground session")));
        f.check_return();
        assert!(result.is_err_and(|e| e.message == BUSY) && unchanged);
    }

    #[tokio::test]
    async fn prompt_selection_aba() {
        let f = reload_fixture(false).await;
        let work = after_ingest(&f, vec![]);
        for agent in ["other", "build"] {
            assert!(set_agent(&f.hub, f.a.id.clone(), agent.into()).is_ok());
        }
        assert_stale(&f, work);
    }

    #[tokio::test]
    async fn prompt_ingest_failure() {
        let f = reload_fixture(false).await;
        let before = f.baseline();
        let req = prompt_req(&f.a, vec![ImageData::new("image/png", "AA==")]);
        let result = handle(&f.hub, &f.conn, req).await;
        f.check_return();
        assert_eq!(INGESTS.get(), 1);
        assert!(
            result.is_err_and(|e| e.message == Failure::Invalid.message()) && f.unchanged(before)
        );
    }

    fn assert_stale(f: &ReloadFixture, work: crate::hub::tests::Paused<Reply>) {
        f.conn.out.drain();
        let before = f.baseline();
        let result = work.finish();
        let unchanged = f.unchanged(before);
        assert!(result.is_err_and(|e| e.code == Some(ref_proto::ERR_CONFIG_STALE)) && unchanged);
    }

    #[tokio::test]
    async fn prompt_variant_aba() {
        let f = reload_fixture(false).await;
        let work = after_ingest(&f, vec![]);
        for variant in ["extra", ""] {
            assert!(set_variant(&f.hub, f.a.id.clone(), Some(variant.into())).is_ok());
        }
        assert_stale(&f, work);
    }

    #[tokio::test]
    async fn prompt_model_and_explicit_changes() {
        for name in ["test/first", "test/second"] {
            let f = reload_fixture(false).await;
            let work = after_ingest(&f, vec![]);
            let req = Request::SetModel {
                session_id: f.a.id.clone(),
                model: ref_proto::ModelRef::parse(name).unwrap(),
            };
            assert!(handle(&f.hub, &f.conn, req).await.is_ok());
            assert!(f.a.lock().model_explicit);
            assert_stale(&f, work);
        }
    }

    #[tokio::test]
    async fn prompt_cwd_aba() {
        let f = reload_fixture(false).await;
        let work = after_ingest(&f, vec![]);
        let cwd = f.a.info().cwd;
        assert!(std::fs::create_dir(Path::new(&cwd).join("next")).is_ok());
        for path in ["next", ".."] {
            assert!(set_cwd(&f.hub, &f.a, path).await.is_ok());
        }
        assert!(f.a.info().cwd == cwd);
        assert_stale(&f, work);
    }

    #[tokio::test]
    async fn prompt_cannot_replace_newer_config() {
        let f = reload_fixture(false).await;
        let work = after_ingest(&f, vec![]);
        f.source.lock().unwrap().warnings.push("D2".into());
        assert!(crate::ops::reload_all(&f.hub, None).await.is_ok());
        assert!(f.a.lock().cfg.warnings == ["D1", "D2"]);
        assert_stale(&f, work);
    }

    #[tokio::test]
    async fn prompt_cannot_follow_reopened_id() {
        let mut f = reload_fixture(true).await;
        let old = f.a.clone();
        let work = after_ingest(&f, vec![]);
        assert!(
            handle(
                &f.hub,
                &f.conn,
                Request::Close {
                    session_id: old.id.clone()
                }
            )
            .await
            .is_ok()
        );
        assert!(
            handle(&f.hub, &f.conn, attach_req(&old, true))
                .await
                .is_ok()
        );
        f.a = f.hub.session(&old.id).expect("reopened");
        assert!(!Arc::ptr_eq(&f.a, &old));
        f.conn.out.drain();
        let before = f.baseline();
        let result = work.finish();
        assert!(result.is_err() && f.unchanged(before));
        let st = old.lock();
        assert!(
            st.closed && st.messages.len() == 1 && st.queue.is_empty() && st.last_run_id.is_none()
        );
    }

    #[tokio::test]
    async fn prompt_equal_config_still_checks_reservation() {
        let f = reload_fixture(false).await;
        *f.source.lock().unwrap() = (*f.a.lock().cfg).clone();
        let before = f.baseline();
        let mut work = Box::pin(handle(&f.hub, &f.conn, prompt_req(&f.a, vec![])));
        let close = f.reserve_during_read(&mut work).await;
        CLOSE.set(Some(close));
        let result = work.await;
        assert!(CLOSE.take().is_none());
        assert!(result.is_err_and(|e| e.message == BUSY) && f.unchanged(before));
        assert_eq!(INGESTS.get(), 0);
    }

    #[tokio::test]
    async fn prompt_late_conflict_does_not_install() {
        let f = reload_fixture(false).await;
        let work = after_ingest(&f, vec![]);
        f.a.lock().text_base.mark_conflict();
        f.probe
            .reached(crate::ops::tests::Point::WatchDone, 1)
            .await;
        f.conn.out.drain();
        let before = f.baseline();
        let result = work.finish();
        assert!(
            result.is_err_and(|e| e.message == crate::ops::SAVE_CONFLICT) && f.unchanged(before)
        );
    }

    #[tokio::test]
    async fn prompt_handoff_precedes_read() {
        let f = reload_fixture(false).await;
        let fence = f.hub.update.settle_edits().await;
        let Err(blocked) = f.hub.update.session_edit() else {
            panic!("handoff")
        };
        let result = handle(&f.hub, &f.conn, prompt_req(&f.a, vec![])).await;
        drop(fence);
        assert!(result.is_err_and(|e| e.message == blocked));
        assert_eq!(f.probe.count(crate::ops::tests::Point::ConfigWait), 0);
        assert_eq!(INGESTS.get(), 0);
    }

    #[tokio::test]
    async fn prompt_load_failure() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("ref-prompt-{}", crate::util::random_hex(8)));
        let root = dir.join("settings");
        assert!(std::fs::create_dir_all(&root).is_ok());
        let root = dunce::canonicalize(root).unwrap_or_else(|_| panic!("settings"));
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        opts.config_dir = Some(root.clone());
        let interrupt = Arc::new(AtomicBool::new(false));
        opts.config_loader = {
            let flag = interrupt.clone();
            Arc::new(move |_| {
                assert!(!flag.load(SeqCst), "synthetic worker failure");
                ref_config::Config::default()
            })
        };
        let hub = Hub::new(opts);
        let s = crate::ops::tests::new_live(&hub).await;
        let conn = hub.add_conn();
        conn.lock().hello = true;
        conn.lock().watch_all = true;
        let cfg = s.lock().cfg.clone();
        let mcp = hub.mcp.counts();
        let manifest = root.join(ref_config::PROFILES_FILE);
        assert!(std::fs::write(&manifest, b"{").is_ok());
        let bad = handle(&hub, &conn, prompt_req(&s, vec![])).await;
        assert!(
            bad.is_err_and(|e| e.code == Some(ref_proto::ERR_CONFIG_UNAVAILABLE)
                && !e.message.contains(root.to_string_lossy().as_ref()))
        );
        assert!(std::fs::remove_file(manifest).is_ok());
        interrupt.store(true, SeqCst);
        let failed = handle(&hub, &conn, prompt_req(&s, vec![])).await;
        assert!(
            failed.is_err_and(|e| e.code == Some(ref_proto::ERR_CONFIG_UNAVAILABLE)
                && e.message == "Config loading was interrupted.")
        );
        assert_eq!(INGESTS.get(), 0);
        assert_eq!(hub.mcp.counts(), mcp);
        assert!(
            conn.out
                .drain()
                .iter()
                .all(|f| matches!(f, ref_proto::ServerFrame::Sessions { .. }))
        );
        assert!(hub.config_files_lock.try_lock().is_ok());
        {
            let st = s.lock();
            assert!(
                Arc::ptr_eq(&cfg, &st.cfg)
                    && st.last_run_id.is_none()
                    && st.queue.is_empty()
                    && st.messages.is_empty()
                    && !st.title_started
            );
        }
        assert!(hub.store.close().is_ok());
        drop((conn, s, hub));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn prompt_explicit_retry_queues_once_and_equal_reload_keeps_cache() {
        let f = reload_fixture(true).await;
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        crate::engine::start_custom_run(&f.hub, &f.a, move |_, _, _| async move {
            let _ = wait.await;
        })
        .unwrap();
        let old = f.a.info();
        let close = paused_close(&f.hub, &f.a);
        let result = handle(&f.hub, &f.conn, prompt_req(&f.a, vec![])).await;
        assert!(
            close
                .finish()
                .is_err_and(|e| e.contains("foreground session"))
        );
        assert!(result.is_err_and(|e| e.message == BUSY));
        assert_eq!(f.probe.count(crate::ops::tests::Point::ConfigWait), 0);
        assert_eq!(INGESTS.get(), 0);
        // Keep the synthetic run paused; no title or provider work in this fixture.
        f.a.lock().title_started = true;
        let mut starts = f.hub.mcp.counts()[1];
        let mut last = None;
        for i in 1..=2 {
            let result = handle(&f.hub, &f.conn, prompt_req(&f.a, vec![]))
                .await
                .unwrap_or_else(|_| panic!("accepted"));
            let mut st = f.a.lock();
            assert!(
                result["queued"] == true
                    && st.queue.len() == i
                    && result["message_id"] == st.queue.back().unwrap().id
            );
            assert!(st.info.agent == old.agent && st.info.model == old.model && !st.model_explicit);
            assert!(st.cfg.model != Some(old.model.clone()));
            if let Some((epoch, cfg)) = last.take() {
                assert!(Arc::ptr_eq(&epoch, &st.route_epoch) && Arc::ptr_eq(&cfg, &st.cfg));
                assert!(
                    st.system
                        .as_ref()
                        .is_some_and(|s| s.len() == 1 && s[0] == "retained")
                );
            } else {
                starts += 1;
                assert!(st.system.is_none());
                st.system = Some(vec!["retained".into()]);
                last = Some((st.route_epoch.clone(), st.cfg.clone()));
            }
            assert_eq!(f.hub.mcp.counts()[1], starts);
        }
        f.hub.shutdown.cancel();
        let _ = release.send(());
        assert!(crate::engine::wait_idle(&f.a, crate::ops::SESSION_STOP_WAIT).await);
    }

    #[tokio::test]
    async fn bad_sid_preserves_access_order() {
        let (hub, _) = fixture(false).await;
        let c = hub.add_conn();
        let id = "@".repeat(4096);
        let attach = |goal| Request::Attach {
            session_id: id.clone(),
            foreground: true,
            limit: None,
            goal,
        };
        let epoch = hub.load_epoch();
        c.lock().readonly = true;
        let fence = hub.update.settle_edits().await;
        let goal = ref_proto::GoalUpdate {
            text: Some("deny".into()),
            files: None,
        };
        assert!(
            crate::api::attach_socket(&hub, &c, 1, attach(Some(goal)))
                .await
                .is_err_and(|e| e.code == Some(ref_proto::ERR_READ_ONLY))
        );
        let Err(busy) = hub.update.session_edit() else {
            panic!("edit busy")
        };
        assert!(
            handle(&hub, &c, attach(None))
                .await
                .is_err_and(|e| e.message == busy)
        );
        drop(fence);
        const MISS: &str = "Session not found or history unavailable.";
        assert!(
            handle(&hub, &c, attach(None))
                .await
                .is_err_and(|e| e.message == MISS)
        );
        c.lock().readonly = false;
        for (req, expected) in [
            (attach(None), MISS),
            (
                Request::Close {
                    session_id: id.clone(),
                },
                "Invalid session id",
            ),
            (
                Request::SetPinned {
                    session_id: id.clone(),
                    pinned: true,
                },
                "Invalid session id",
            ),
            (
                Request::Delete {
                    session_id: id.clone(),
                },
                "Session deletion could not be confirmed.",
            ),
        ] {
            assert!(
                handle(&hub, &c, req)
                    .await
                    .is_err_and(|e| e.message == expected)
            );
            assert!(Arc::ptr_eq(&epoch, &hub.load_epoch()));
        }
    }

    #[tokio::test]
    async fn closed_pin_orders_with_install() {
        for text in [false, true] {
            let (hub, s) = fixture(text).await;
            let c = hub.add_conn();
            c.lock().hello = true;
            let pin = |pinned| Request::SetPinned {
                session_id: s.id.clone(),
                pinned,
            };
            for pinned in [true, false] {
                let a = hub.session(&s.id).expect("live");
                crate::ops::close_session(&hub, &a).await;
                let (h, id) = (hub.clone(), s.id.clone());
                let loading = paused("read-history", async move {
                    crate::ops::get_or_load(&h, &id).await
                });
                let changed = handle(&hub, &c, pin(pinned)).await;
                assert!(loading.finish().is_err() && changed.is_ok());
                let b = crate::ops::get_or_load(&hub, &s.id)
                    .await
                    .unwrap_or_else(|_| panic!("load"));
                assert!(b.info().pinned_at.is_some() == pinned);
                b.lock()
                    .messages
                    .push(user_message(MessageSource::Human, "edit".into(), vec![]));
                crate::ops::persist(&hub, &b);
                let saved = hub.store.load(&s.id).unwrap_or_else(|_| panic!("history"));
                assert!(
                    saved.info.pinned_at == b.info().pinned_at && !b.lock().text_base.conflicted()
                );
                assert_eq!(saved.messages.len(), b.lock().messages.len());
            }
            let b = hub.session(&s.id).expect("live");
            crate::ops::close_session(&hub, &b).await;
            let (h, other, req) = (hub.clone(), c.clone(), pin(true));
            let pending = paused("pin-miss", async move { handle(&h, &other, req).await });
            assert!(crate::ops::get_or_load(&hub, &s.id).await.is_ok());
            assert!(pending.finish().is_err());
            let current = hub.session(&s.id).expect("installed");
            crate::ops::close_session(&hub, &current).await;
            let (hit, ready) = mpsc::sync_channel(1);
            let (release, wait) = mpsc::sync_channel(1);
            PIN_WORKER.set(Some((hit, wait)));
            {
                // The first yield is the join of a blocking writer. Drop only its requester.
                let mut write = std::pin::pin!(handle(&hub, &c, pin(true)));
                assert!(futures_util::poll!(&mut write).is_pending());
                assert!(ready.recv_timeout(crate::ops::SESSION_STOP_WAIT).is_ok());
            }
            let blocked = hub.loadable_session(&s.id).is_err() && hub.begin_delete(&s.id).is_err();
            assert!(release.send(()).is_ok());
            assert!(blocked);
            assert!(
                tokio::time::timeout(crate::ops::SESSION_STOP_WAIT, async {
                    while hub.loadable_session(&s.id).is_err() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .is_ok()
            );
            assert!(
                hub.store
                    .load(&s.id)
                    .is_ok_and(|p| p.info.pinned_at.is_some())
            );
        }
    }

    #[tokio::test]
    async fn history_notice_cannot_overtake_delete() {
        use ref_proto::ServerFrame;
        let (hub, s) = fixture(false).await;
        let clients = [hub.add_conn(), hub.add_conn()];
        for c in &clients {
            c.lock().hello = true;
        }
        let (h, a) = (hub.clone(), s.clone());
        let close = paused("announce", async move {
            crate::ops::close_session(&h, &a).await
        });
        let delete = || Request::Delete {
            session_id: s.id.clone(),
        };
        let early = handle(&hub, &clients[0], delete()).await;
        close.finish();
        if early.is_err() {
            let pin = Request::SetPinned {
                session_id: s.id.clone(),
                pinned: true,
            };
            assert!(handle(&hub, &clients[0], pin).await.is_ok());
            assert!(handle(&hub, &clients[0], delete()).await.is_ok());
        }
        for c in &clients {
            let order: Vec<_> = c
                .out
                .drain()
                .into_iter()
                .filter_map(|f| match f {
                    ServerFrame::HistoryChanged {
                        change: Some(HistoryChange::Upserted { .. }),
                        ..
                    } => Some(1),
                    ServerFrame::HistoryChanged {
                        change: Some(HistoryChange::Pinned { .. }),
                        ..
                    } => Some(2),
                    ServerFrame::HistoryChanged {
                        change: Some(HistoryChange::Deleted { .. }),
                        ..
                    } => Some(3),
                    _ => None,
                })
                .collect();
            assert_eq!(order, [1, 2, 3]);
        }
        assert!(early.is_err());
    }

    #[tokio::test]
    async fn late_session_edits_are_silent() {
        for point in ["rename", "goal", "agent", "compact", "shell"] {
            let (hub, s) = fixture(false).await;
            let c = hub.add_conn();
            c.lock().hello = true;
            c.lock().watch_all = true;
            let (h, a, other) = (hub.clone(), s.clone(), c.clone());
            let task = paused(point, async move {
                let session_id = a.id.clone();
                let req = match point {
                    "rename" => Request::Rename {
                        session_id,
                        name: "late".into(),
                    },
                    "agent" => Request::SetAgent {
                        session_id,
                        agent: a.info().agent,
                    },
                    "goal" => Request::SetGoal {
                        session_id,
                        goal: None,
                    },
                    "compact" => Request::Compact { session_id },
                    _ => {
                        run_shell(h, a, "\0fixture-output".into()).await;
                        return true;
                    }
                };
                handle(&h, &other, req).await.is_err()
            });
            crate::ops::close_session(&hub, &s).await;
            assert!(handle(&hub, &c, attach_req(&s, true)).await.is_ok());
            c.out.drain();
            assert!(task.finish());
            assert!(
                !c.out
                    .drain()
                    .iter()
                    .any(|f| matches!(f, ref_proto::ServerFrame::Event { .. }))
            );
            assert_eq!(s.lock().messages.len(), 1);
        }
    }

    #[test]
    fn restore_reserve_covers_the_response_envelope() {
        for queued in [false, true] {
            let mut result = json!({"text": "\0\"\n", "images": []});
            if queued {
                result["removed"] = Value::Bool(true);
            }
            let body = serde_json::to_vec(&result).unwrap().len();
            let frame = ref_proto::ServerFrame::Response {
                id: u64::MAX,
                ok: true,
                result,
                error: None,
                code: None,
            };
            let total = serde_json::to_vec(&frame).unwrap().len();
            assert!(total > body && total - body <= RESTORE_ENVELOPE);
        }
    }

    #[test]
    fn listed_files_use_slashes_for_nested_files_and_directories() {
        let root = std::env::temp_dir().join(format!("ref-list-{}", crate::util::random_hex(8)));
        let nested = root.join("src").join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.join("src").join("parser.rs"), "").unwrap();
        std::fs::write(nested.join("deep.rs"), "").unwrap();
        let mut listed = walk_files(&root);
        std::fs::remove_dir_all(&root).unwrap();
        listed.sort();
        assert_eq!(
            listed,
            ["src/", "src/parser.rs", "src/sub/", "src/sub/deep.rs"]
        );
    }

    #[test]
    fn templates() {
        assert_eq!(
            expand_template("fix $ARGUMENTS now", "the bug"),
            "fix the bug now"
        );
        assert_eq!(expand_template("a=$1 b=$2", "x y z"), "a=x b=y z");
        assert_eq!(expand_template("plain", "extra"), "plain\n\nextra");
    }

    #[test]
    fn fuzzy() {
        let files: Vec<String> = [
            "src/main.rs",
            "src/engine.rs",
            "docs/main_notes.md",
            "Cargo.toml",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let r = fuzzy_filter(&files, "main", 10);
        assert_eq!(r[0], "src/main.rs");
        assert!(!r.contains(&"Cargo.toml".to_string()));
        assert_eq!(fuzzy_filter(&files, "eng", 10)[0], "src/engine.rs");
        assert_eq!(fuzzy_filter(&files, "", 2).len(), 2);
    }

    #[test]
    fn binary_completions_include_builtins_and_rank_prefix_before_substring() {
        let dir = std::env::temp_dir().join(format!("ref-bin-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let exe_1 = dir.join("git-custom");
            let exe_2 = dir.join("my-git-helper");
            let non_exe = dir.join("git-not-executable");
            std::fs::write(&exe_1, "#!/bin/sh\n").unwrap();
            std::fs::write(&exe_2, "#!/bin/sh\n").unwrap();
            std::fs::write(&non_exe, "plain text").unwrap();
            std::fs::set_permissions(&exe_1, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&exe_2, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&non_exe, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        #[cfg(windows)]
        {
            std::fs::write(dir.join("git-custom.exe"), "").unwrap();
            std::fs::write(dir.join("my-git-helper.cmd"), "").unwrap();
            std::fs::write(dir.join("git-not-executable.txt"), "plain text").unwrap();
        }
        let all = collect_binaries(dir.as_os_str(), None);
        std::fs::remove_dir_all(&dir).unwrap();
        for builtin in SHELL_BUILTINS {
            assert!(
                all.iter().any(|b| b == builtin),
                "missing builtin {builtin}"
            );
        }
        assert!(all.contains(&"git-custom".to_string()), "{all:?}");
        assert!(all.contains(&"my-git-helper".to_string()), "{all:?}");
        assert!(!all.contains(&"git-custom.exe".to_string()), "{all:?}");
        assert!(!all.contains(&"git-not-executable".to_string()), "{all:?}");
        assert!(
            !all.contains(&"git-not-executable.txt".to_string()),
            "{all:?}"
        );
        let git_matches = filter_binaries(&all, "git", 50);
        assert_eq!(git_matches, vec!["git-custom", "my-git-helper"]);
        assert_eq!(filter_binaries(&all, "git", 1), vec!["git-custom"]);
    }

    #[test]
    fn windows_pathext_stripping_custom_extensions_and_case_dedup() {
        use std::ffi::OsStr;
        let root = std::env::temp_dir().join(format!("ref-winbin-{}", crate::util::random_hex(8)));
        let dir_a = root.join("a");
        let dir_b = root.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        std::fs::write(dir_a.join("cargo.exe"), "").unwrap();
        std::fs::write(dir_a.join("NPM.CMD"), "").unwrap();
        std::fs::write(dir_a.join("my.tool.bat"), "").unwrap();
        std::fs::write(dir_a.join("Git.EXE"), "").unwrap();
        std::fs::write(dir_a.join("ECHO.EXE"), "").unwrap();
        std::fs::write(dir_a.join("runner.py"), "").unwrap();
        std::fs::write(dir_a.join("README.md"), "").unwrap();
        std::fs::write(dir_a.join("bare-no-ext"), "").unwrap();
        std::fs::write(dir_b.join("git.cmd"), "").unwrap();
        std::fs::write(dir_b.join("npm.exe"), "").unwrap();

        let joined_path = std::env::join_paths([&dir_a, &dir_b]).unwrap();
        let default_bins = collect_binaries_for_platform(&joined_path, None, true);
        assert!(
            default_bins.contains(&"cargo".to_string()),
            "{default_bins:?}"
        );
        assert!(!default_bins.contains(&"cargo.exe".to_string()));
        assert!(
            default_bins.contains(&"NPM".to_string()),
            "{default_bins:?}"
        );
        assert!(
            !default_bins.contains(&"npm".to_string()),
            "{default_bins:?}"
        );
        assert!(default_bins.contains(&"my.tool".to_string()));
        assert!(default_bins.contains(&"Git".to_string()));
        assert!(!default_bins.contains(&"git".to_string()));
        assert!(default_bins.contains(&"echo".to_string()));
        assert!(!default_bins.contains(&"ECHO".to_string()));
        assert!(!default_bins.contains(&"runner".to_string()));
        assert!(!default_bins.contains(&"README".to_string()));
        assert!(!default_bins.contains(&"bare-no-ext".to_string()));

        let custom_bins =
            collect_binaries_for_platform(&joined_path, Some(OsStr::new(".EXE;.PY")), true);
        assert!(custom_bins.contains(&"runner".to_string()));
        assert!(custom_bins.contains(&"cargo".to_string()));
        assert!(!custom_bins.contains(&"my.tool".to_string()));
        // npm.exe from dir_b matches .EXE while NPM.CMD from dir_a is excluded!
        assert!(custom_bins.contains(&"npm".to_string()));
        assert!(!custom_bins.contains(&"NPM".to_string()));

        assert_eq!(
            parse_pathext(Some(OsStr::new(" ; . "))),
            vec!["com", "exe", "bat", "cmd"]
        );
        assert_eq!(windows_binary_stem(".exe", &["exe".into()]), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn history_hub(rows: &[(&str, MessageSource, &str)]) -> (Arc<Hub>, Arc<Conn>) {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("ref-api-history-{}", crate::util::random_hex(8)));
        let legacy = dir.join("sessions");
        assert!(std::fs::create_dir_all(&legacy).is_ok());
        let info = SessionInfo {
            id: "s".into(),
            name: "history".into(),
            title: String::new(),
            agent: "build".into(),
            model: Default::default(),
            cwd: dir.to_string_lossy().into_owned(),
            created_at: 1,
            updated_at: 2,
            status: ref_proto::SessionStatus::Idle,
            attached: 0,
            live: false,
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
        let messages = rows
            .iter()
            .enumerate()
            .map(|(i, (id, source, text))| {
                use base64::Engine as _;
                let mut images = Vec::new();
                if *source == MessageSource::Human {
                    let mut bytes = std::io::Cursor::new(Vec::new());
                    let pixels =
                        image::RgbaImage::from_pixel(2, 2, image::Rgba([i as u8, 0, 0, 255]));
                    assert!(pixels.write_to(&mut bytes, image::ImageFormat::Png).is_ok());
                    images.push(ImageData::new(
                        "image/png",
                        base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()),
                    ));
                }
                let mut m = user_message(source.clone(), (*text).into(), images);
                m.id = (*id).into();
                m
            })
            .collect();
        let data = serde_json::to_vec(&crate::store::Persisted {
            info,
            messages,
            reported: false,
            context_notice: false,
            model_explicit: false,
            window_start_seq: 0,
            force_persist: false,
        })
        .unwrap_or_else(|_| panic!("history fixture"));
        assert!(std::fs::write(legacy.join("s.json"), data).is_ok());
        let mut opts = crate::HubOptions::new(dir);
        opts.home = None;
        opts.config_loader = Arc::new(|_| ref_config::Config::default());
        let hub = Hub::new(opts);
        let conn = hub.add_conn();
        conn.lock().hello = true;
        (hub, conn)
    }

    async fn history_attach(hub: &Arc<Hub>, conn: &Arc<Conn>) -> SessionSnapshot {
        let result = handle(
            hub,
            conn,
            Request::Attach {
                session_id: "s".into(),
                foreground: true,
                limit: None,
                goal: None,
            },
        )
        .await
        .unwrap_or_else(|_| panic!("attach"));
        serde_json::from_value(result["snapshot"].clone()).unwrap_or_else(|_| panic!("snapshot"))
    }

    #[tokio::test]
    async fn duplicate_history_is_pageable_without_alias_authority() {
        use MessageSource::{Compaction, Human};
        let (hub, conn) = history_hub(&[
            ("x", Human, "old\ntext"),
            ("c", Compaction, "summary"),
            ("x", Human, "new"),
            ("t", Human, "tail"),
        ]);
        let snap = history_attach(&hub, &conn).await;
        assert!(snap.start_seq == 3 && snap.total_messages == 4 && snap.messages.len() == 1);
        let result = messages(&hub, "s".into(), None, Some(0), Some(4), None)
            .await
            .unwrap_or_else(|_| panic!("range"));
        let page: Vec<Message> = serde_json::from_value(result["messages"].clone())
            .unwrap_or_else(|_| panic!("messages"));
        assert!(page.iter().map(|m| m.id.as_str()).eq([
            "history-dup@0",
            "c",
            "history-dup@2",
            "t"
        ]));
        for (i, body) in [(0, "old\ntext"), (2, "new")] {
            let m = &page[i];
            assert!(
                m.source == MessageSource::Reminder
                    && m.raw_text().contains(body)
                    && m.parts.iter().all(|p| matches!(p, Part::Text { .. }))
                    && m.goal_context.is_none()
            );
        }
        for i in (1..4).rev() {
            let prev = messages(
                &hub,
                "s".into(),
                Some(page[i].id.clone()),
                None,
                None,
                Some(1),
            )
            .await
            .unwrap_or_else(|_| panic!("before"));
            assert!(
                prev["start_seq"] == i - 1
                    && prev["end_seq"] == i
                    && prev["messages"][0]["id"] == page[i - 1].id.as_str()
            );
        }
        for mid in ["x", "history-dup@0", "history-dup@2"] {
            assert!(
                matches!(get_image(&hub, &conn, "s".into(), format!("{mid}:1:0")).await,
                Err(e) if e.code.is_none() && e.message == IMAGE_GONE)
            );
            assert!(
                undo(&hub, &conn, "s".into(), Some(mid.into()))
                    .await
                    .is_err()
            );
        }
        let tail = get_image(&hub, &conn, "s".into(), "t:1:0".into())
            .await
            .unwrap_or_else(|_| panic!("tail image"));
        assert!(
            tail["image"]["data"]
                .as_str()
                .is_some_and(|data| !data.is_empty())
        );
        let _ = conn.out.drain();
        let reply = undo(&hub, &conn, "s".into(), None)
            .await
            .unwrap_or_else(|_| panic!("undo tail"));
        assert!(
            reply["text"] == "tail" && reply["images"].as_array().is_some_and(|a| a.len() == 1)
        );
        assert!(conn.out.drain().into_iter().any(|f| matches!(f, ref_proto::ServerFrame::Event {
            event: ref_proto::SessionEvent::Reset { start_seq: 2, total_messages: 3, messages, .. }, ..
        } if messages.len() == 1 && messages[0].id == "history-dup@2")));
        assert!(undo(&hub, &conn, "s".into(), None).await.is_err());
        let snap = history_attach(&hub, &conn).await;
        assert!(
            snap.start_seq == 2
                && snap.total_messages == 3
                && snap.messages.len() == 1
                && snap.messages[0].id == "history-dup@2"
        );
        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
    }

    #[tokio::test]
    async fn aliases_require_the_exact_display_projection() {
        use MessageSource::Human;
        for indexed in [true, false] {
            let long = "a".repeat(crate::session::PAGE_BYTES);
            let (hub, conn) = history_hub(&[
                ("history-dup@2", Human, "occupied"),
                ("history-dup@2@1", Human, "also occupied"),
                ("x", Human, &long),
                ("x", Human, "history-dup@2@2"),
                ("history-gap@5", Human, "gap name"),
                ("history-gap@5@1", Human, "bad"),
            ]);
            assert!(hub.store.flush().is_ok());
            {
                let db = rusqlite::Connection::open(&hub.store.path)
                    .unwrap_or_else(|_| panic!("fixture"));
                if !indexed {
                    assert!(db.execute_batch("DROP INDEX messages_id").is_ok());
                }
                assert!(matches!(
                    db.execute(
                        "UPDATE messages SET data='{' WHERE session_id='s' AND seq=5",
                        [],
                    ),
                    Ok(1)
                ));
            }
            let snap = history_attach(&hub, &conn).await;
            assert!(
                snap.start_seq == 5
                    && snap.total_messages == 6
                    && snap.messages.len() == 1
                    && snap.messages[0].id == "history-gap@5@2"
            );
            let before = |id: &str| messages(&hub, "s".into(), Some(id.into()), None, None, None);
            for id in [
                "history-gap@5",
                "history-gap@5@1",
                "history-dup@2",
                "history-dup@2@1",
                "history-dup@2@0",
                "history-dup@2@02",
                "history-dup@02@2",
                "history-dup@+2@2",
                "history-dup@2@2@1",
                "history-gap@2@2",
                "history-dup@6",
                "history-dup@2@3",
                "history-dup@18446744073709551616",
                "history-gap@5@18446744073709551616",
                "x",
            ] {
                assert!(matches!(before(id).await, Err(e) if e.message == MESSAGE_GONE));
            }
            let pair = before("history-gap@5@2")
                .await
                .unwrap_or_else(|_| panic!("pair"));
            assert!(
                pair["start_seq"] == 3
                    && pair["end_seq"] == 5
                    && pair["messages"][0]["id"] == "history-dup@3"
            );
            let large = before("history-dup@3")
                .await
                .unwrap_or_else(|_| panic!("oversize first row"));
            assert!(
                large["start_seq"] == 2
                    && large["end_seq"] == 3
                    && large["messages"][0]["id"] == "history-dup@2@2"
            );
            let first = before("history-dup@2@2")
                .await
                .unwrap_or_else(|_| panic!("first rows"));
            assert!(first["start_seq"] == 0 && first["end_seq"] == 2);
            let forward = messages(&hub, "s".into(), None, Some(2), Some(6), None)
                .await
                .unwrap_or_else(|_| panic!("forward"));
            assert!(forward["end_seq"] == 3 && forward["messages"] == large["messages"]);
            let s = hub.session("s").expect("live");
            let mut shadow = user_message(Human, "held".into(), vec![]);
            shadow.id = "history-gap@5@2".into();
            s.lock().handoff_queue = Some(vec![shadow].into());
            assert!(before("history-gap@5@2").await.is_err());
            let _ = hub.store.close();
            let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
        }
    }

    #[tokio::test]
    async fn strict_undo_reinstalls_the_barrier_and_keeps_the_unique_tail() {
        use MessageSource::{Compaction, Human};
        let (hub, conn) = history_hub(&[
            ("early", Human, "older"),
            ("x", Human, "old"),
            ("c", Compaction, "first"),
            ("x", Human, "new"),
            ("t", Human, "tail"),
            ("d", Compaction, "second"),
        ]);
        let snap = history_attach(&hub, &conn).await;
        assert!(snap.start_seq == 5 && snap.total_messages == 6);
        let _ = conn.out.drain();
        for id in ["early", "x", "c", "history-dup@3"] {
            assert!(
                matches!(undo(&hub, &conn, "s".into(), Some(id.into())).await,
                Err(e) if e.code.is_none())
            );
        }
        assert!(!conn.out.drain().into_iter().any(|f| matches!(
            f,
            ref_proto::ServerFrame::Event {
                event: ref_proto::SessionEvent::Reset { .. },
                ..
            }
        )));
        assert!(
            get_image(&hub, &conn, "s".into(), "early:1:0".into())
                .await
                .is_ok()
        );
        assert!(
            undo(&hub, &conn, "s".into(), Some("d".into()))
                .await
                .is_ok()
        );
        let s = hub.session("s").expect("live");
        {
            let st = s.lock();
            assert!(
                st.history_barrier
                    && st.window_start_seq == 4
                    && st.messages.len() == 1
                    && st.messages[0].id == "t"
                    && st.text_base.id_floor() == 4
            );
        }
        assert!(
            matches!(undo(&hub, &conn, "s".into(), Some("t".into())).await,
            Ok(v) if v["text"] == "tail")
        );
        assert!(undo(&hub, &conn, "s".into(), None).await.is_err());
        crate::ops::close_session(&hub, &s).await;
        assert!(hub.session("s").is_none());
        assert!(
            get_image(&hub, &conn, "s".into(), "x:1:0".into())
                .await
                .is_err()
        );
        assert!(
            get_image(&hub, &conn, "s".into(), "early:1:0".into())
                .await
                .is_ok()
        );
        let again = history_attach(&hub, &conn).await;
        assert!(
            again.start_seq == 3
                && again.total_messages == 4
                && again.messages.len() == 1
                && again.messages[0].id == "history-dup@3"
        );
        assert!(hub.store.flush().is_ok());
        {
            let db =
                rusqlite::Connection::open(&hub.store.path).unwrap_or_else(|_| panic!("fixture"));
            assert!(matches!(
                db.execute("DELETE FROM messages WHERE session_id='s' AND seq=1", []),
                Ok(1)
            ));
        }
        // A fresh single-hit query alone would now grant the old ambiguous key.
        assert!(matches!(
            hub.store.load_bound("s", "x", Some(4)),
            Ok(Some((3, _)))
        ));
        assert!(
            matches!(get_image(&hub, &conn, "s".into(), "x:1:0".into()).await,
            Err(e) if e.message == IMAGE_GONE && e.code.is_none())
        );
        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
    }

    #[derive(Clone, Copy, PartialEq)]
    enum PageRoute {
        Range,
        Before,
        Mixed,
    }

    fn range_req(start: u64, end: u64, limit: Option<u32>) -> Request {
        Request::Messages {
            session_id: "s".into(),
            before: None,
            start_seq: Some(start),
            end_seq: Some(end),
            limit,
        }
    }

    fn before_req(id: &str, limit: Option<u32>) -> Request {
        Request::Messages {
            session_id: "s".into(),
            before: Some(id.into()),
            start_seq: None,
            end_seq: None,
            limit,
        }
    }

    fn page_gone(reply: &Reply) -> bool {
        matches!(reply, Err(e) if e.message == MESSAGE_GONE && e.code.is_none())
    }

    // Check the actual wire projection, including the absence of inline image bytes.
    fn exact_page(reply: &Reply, start: u64, rows: &[(&str, &str, bool)]) -> bool {
        let Ok(v) = reply else { return false };
        let Ok(page) = serde_json::from_value::<Vec<Message>>(v["messages"].clone()) else {
            return false;
        };
        v["start_seq"] == start
            && v["end_seq"] == start + rows.len() as u64
            && v["more_before"] == (start > 0)
            && page.len() == rows.len()
            && page.iter().zip(rows).all(|(m, &(id, text, picture))| {
                m.id == id
                    && m.raw_text() == text
                    && match m.parts.as_slice() {
                        [Part::Text { .. }] => !picture,
                        [Part::Text { .. }, Part::Image { image, .. }] => {
                            picture
                                && image.is_stub()
                                && image.id.as_deref() == Some(format!("{id}:1:0").as_str())
                        }
                        _ => false,
                    }
            })
    }

    fn text_row(id: &str, text: &str) -> Message {
        let mut row = user_message(MessageSource::Human, text.into(), vec![]);
        row.id = id.into();
        row
    }

    fn page_history(route: PageRoute, disk_text: &str) -> (Arc<Hub>, Arc<Conn>) {
        use MessageSource::{Compaction, Human};
        let mut rows = vec![("p", Human, "old")];
        if route == PageRoute::Mixed {
            rows.push(("d", Human, disk_text));
        }
        rows.extend([("c", Compaction, "summary"), ("t", Human, "new")]);
        history_hub(&rows)
    }

    #[derive(Debug, PartialEq)]
    enum PageOutcome {
        Gone,
        ReusedStub,
        Unexpected,
    }

    async fn collision_reply(route: PageRoute, readonly: bool) -> PageOutcome {
        let (hub, owner) = page_history(route, "disk");
        let snap = history_attach(&hub, &owner).await;
        let s = hub.session("s").expect("live");
        let mixed = route == PageRoute::Mixed;
        let window = if mixed { 2 } else { 1 };
        assert!(snap.start_seq == window && snap.total_messages == window + 2);
        {
            let st = s.lock();
            assert!(
                st.window_start_seq == window
                    && !st.text_base.ambiguous("p")
                    && st.messages.iter().map(|m| m.id.as_str()).eq(["c", "t"])
                    && st.queue.is_empty()
                    && st.handoff_queue.is_none()
            );
        }
        let conn = if readonly {
            let observer = hub.add_conn();
            observer.lock().hello = true;
            observer.lock().readonly = true;
            let _ = history_attach(&hub, &observer).await;
            observer
        } else {
            owner
        };
        let ask = |req| handle(&hub, &conn, req);
        let image = |id: &str| Request::GetImage {
            session_id: "s".into(),
            image_id: format!("{id}:1:0"),
        };
        let old = ask(range_req(0, 1, None)).await;
        assert!(exact_page(&old, 0, &[("p", "old", true)]));
        let a = ask(image("p"))
            .await
            .unwrap_or_else(|_| panic!("prefix image"));
        let b = ask(image("t"))
            .await
            .unwrap_or_else(|_| panic!("tail image"));
        assert!(
            a["image"]["data"].as_str().is_some_and(|v| !v.is_empty())
                && b["image"]["data"].as_str().is_some_and(|v| !v.is_empty())
                && a["image"]["data"] != b["image"]["data"]
        );
        let clean = [
            ("d", "disk", true),
            ("c", "summary", false),
            ("t", "new", true),
        ];
        let visible = if mixed { &clean[..] } else { &clean[1..] };
        assert!(exact_page(
            &ask(range_req(1, window + 2, None)).await,
            1,
            visible
        ));

        // An anomalous unsaved resident, not a duplicate seen during import.
        {
            let mut st = s.lock();
            let mut copy = st.messages[1].clone();
            copy.id = "p".into();
            st.messages.push(copy);
            if route == PageRoute::Before {
                st.messages.push(text_row("z", "anchor"));
            }
        }
        let reply = ask(match route {
            PageRoute::Range => range_req(3, 4, None),
            PageRoute::Before => before_req("z", Some(1)),
            PageRoute::Mixed => range_req(1, 5, Some(4)),
        })
        .await;
        let mut wrong = if mixed { clean.to_vec() } else { Vec::new() };
        wrong.push(("p", "new", true));
        let outcome = if page_gone(&reply) {
            PageOutcome::Gone
        } else if exact_page(&reply, if mixed { 1 } else { 3 }, &wrong) {
            PageOutcome::ReusedStub
        } else {
            PageOutcome::Unexpected
        };

        assert!(page_gone(&ask(range_req(0, 1, None)).await));
        assert!(page_gone(&ask(before_req("p", None)).await));
        assert!(
            ask(image("p"))
                .await
                .is_err_and(|e| e.message == IMAGE_GONE && e.code.is_none())
        );
        if mixed {
            assert!(page_gone(&ask(range_req(0, 5, None)).await));
            assert!(exact_page(&ask(range_req(1, 4, None)).await, 1, &clean));
        }
        let tail = ask(range_req(window + 1, window + 2, None)).await;
        assert!(exact_page(&tail, window + 1, &[("t", "new", true)]));
        assert!(ask(image("t")).await.is_ok_and(|v| v == b));
        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
        outcome
    }

    async fn reject_collision(route: PageRoute) {
        // Collect both before asserting: ReusedStub is the specific pre-fix failure.
        let owner = collision_reply(route, false).await;
        let observer = collision_reply(route, true).await;
        assert_eq!([owner, observer], [PageOutcome::Gone, PageOutcome::Gone]);
    }

    #[tokio::test]
    async fn range_rejects_resident_prefix_collision() {
        reject_collision(PageRoute::Range).await;
    }

    #[tokio::test]
    async fn unique_before_cannot_return_occupied_id() {
        reject_collision(PageRoute::Before).await;
    }

    #[tokio::test]
    async fn mixed_page_checks_prefix_outside_disk_slice() {
        reject_collision(PageRoute::Mixed).await;
    }

    async fn prefix_page_controls(indexed: bool) {
        use MessageSource::{Compaction, Human};
        let (hub, conn) = history_hub(&[
            ("p", Human, "broken"),
            ("x", Human, "one"),
            ("x", Human, "two"),
            ("d", Human, "disk"),
            ("c", Compaction, "summary"),
            ("t", Human, "new"),
        ]);
        assert!(hub.store.flush().is_ok());
        {
            let db =
                rusqlite::Connection::open(&hub.store.path).unwrap_or_else(|_| panic!("fixture"));
            if !indexed {
                assert!(db.execute_batch("DROP INDEX messages_id").is_ok());
            }
            assert!(matches!(
                db.execute(
                    "UPDATE messages SET data='{' WHERE session_id='s' AND seq=0",
                    [],
                ),
                Ok(1)
            ));
            assert!(matches!(
                db.execute(
                    "INSERT INTO messages(session_id,seq,id,data) VALUES('other',0,'u','{')",
                    [],
                ),
                Ok(1)
            ));
        }
        assert!(history_attach(&hub, &conn).await.start_seq == 4);
        let s = hub.session("s").expect("live");
        {
            let mut st = s.lock();
            assert!(st.text_base.ambiguous("x") && !st.text_base.ambiguous("p"));
            st.messages.push(text_row("u", "unsaved"));
            st.queue.push_back(text_row("q", "queued"));
            st.handoff_queue = Some(vec![text_row("held", "shadow")].into());
        }
        let ask = |req| handle(&hub, &conn, req);
        let rows = [
            ("d", "disk", true),
            ("c", "summary", false),
            ("t", "new", true),
            ("u", "unsaved", false),
        ];
        assert!(exact_page(&ask(range_req(3, 7, None)).await, 3, &rows));
        assert!(exact_page(&ask(range_req(4, 7, None)).await, 4, &rows[1..]));
        assert!(exact_page(
            &ask(before_req("u", None)).await,
            4,
            &rows[1..3]
        ));
        assert!(exact_page(
            &ask(before_req("c", Some(1))).await,
            3,
            &rows[..1]
        ));
        for (anchor, seq, alias) in [
            ("d", 2, "history-dup@2"),
            ("history-dup@2", 1, "history-dup@1"),
            ("history-dup@1", 0, "history-gap@0"),
        ] {
            let v = ask(before_req(anchor, Some(1)))
                .await
                .unwrap_or_else(|_| panic!("disk anchor"));
            assert!(
                v["start_seq"] == seq && v["end_seq"] == seq + 1 && v["messages"][0]["id"] == alias
            );
        }
        assert!(page_gone(&ask(before_req("history-gap@2", None)).await));
        assert!(page_gone(&ask(before_req("held", None)).await));
        // The damaged column still owns p. Neither a later hit in a batch nor
        // an occupied anchor with a clean preceding page may be overlooked.
        s.lock()
            .messages
            .extend([text_row("p", "plain"), text_row("z", "anchor")]);
        assert!(page_gone(&ask(range_req(6, 8, None)).await));
        assert!(page_gone(&ask(before_req("z", Some(3))).await));
        assert!(page_gone(&ask(before_req("p", Some(1))).await));
        assert!(page_gone(&ask(range_req(3, 8, None)).await));
        assert!(exact_page(
            &ask(range_req(6, 8, Some(0))).await,
            6,
            &rows[3..]
        ));
        assert!(exact_page(&ask(range_req(7, 7, None)).await, 7, &[]));
        assert!(exact_page(&ask(range_req(7, 4, None)).await, 7, &[]));
        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
    }

    async fn byte_capped_page(route: PageRoute) {
        let long = "a".repeat(crate::session::PAGE_BYTES);
        for capped in [true, false] {
            // Vary d only across fresh imports; the live prefix is immutable.
            let text = if capped { long.as_str() } else { "short" };
            let (hub, conn) = page_history(route, text);
            let _ = history_attach(&hub, &conn).await;
            let s = hub.session("s").expect("live");
            let (req, start, safe) = {
                let mut st = s.lock();
                let p = text_row("p", "occupied");
                match route {
                    PageRoute::Range => {
                        st.messages.extend([text_row("u", text), p]);
                        (range_req(3, 5, Some(2)), 3, ("u", text, false))
                    }
                    PageRoute::Before => {
                        st.messages
                            .extend([p, text_row("u", text), text_row("z", "anchor")]);
                        (before_req("z", Some(2)), 4, ("u", text, false))
                    }
                    PageRoute::Mixed => {
                        st.messages.push(p);
                        (range_req(1, 5, Some(4)), 1, ("d", text, true))
                    }
                }
            };
            let reply = handle(&hub, &conn, req).await;
            if capped {
                assert!(exact_page(&reply, start, &[safe]));
            } else {
                assert!(page_gone(&reply));
            }
            let _ = hub.store.close();
            let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
        }
    }

    #[tokio::test]
    async fn page_proof_tracks_only_returned_residents() {
        for indexed in [true, false] {
            prefix_page_controls(indexed).await;
        }
        for route in [PageRoute::Range, PageRoute::Before, PageRoute::Mixed] {
            byte_capped_page(route).await;
        }
        let (hub, conn) = page_history(PageRoute::Range, "disk");
        let _ = history_attach(&hub, &conn).await;
        let s = hub.session("s").expect("live");
        let (seq, identical) = hub
            .store
            .load_bound("s", "p", Some(1))
            .ok()
            .flatten()
            .expect("prefix");
        assert!(seq == 0 && identical.image("p:1:0").is_some_and(|i| !i.is_stub()));
        s.lock().messages.push(identical);
        assert!(page_gone(&handle(&hub, &conn, range_req(3, 4, None)).await));
        {
            let mut st = s.lock();
            st.messages.pop();
            st.messages
                .extend((0..1001).map(|i| text_row(&format!("n{i}"), "short")));
        }
        for (limit, count) in [
            (Some(0), 1),
            (Some(1), 1),
            (None, 100),
            (Some(u32::MAX), 1000),
        ] {
            let next = handle(&hub, &conn, range_req(3, u64::MAX, limit))
                .await
                .unwrap_or_else(|_| panic!("forward"));
            let prev = handle(&hub, &conn, before_req("n1000", limit))
                .await
                .unwrap_or_else(|_| panic!("backward"));
            assert!(
                next["start_seq"] == 3
                    && next["end_seq"] == 3 + count
                    && prev["start_seq"] == 1003 - count
                    && prev["end_seq"] == 1003
            );
        }
        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&hub.opts.data_dir);

        // With W=0 neither direction needs the DB. A supplied anchor wins over a range.
        let (hub, conn) = history_hub(&[("a", MessageSource::Human, "local")]);
        assert!(history_attach(&hub, &conn).await.start_seq == 0);
        hub.session("s")
            .expect("live")
            .lock()
            .messages
            .push(text_row("z", "anchor"));
        assert!(hub.store.close().is_ok());
        let mut req = range_req(1, 2, None);
        if let Request::Messages { before, .. } = &mut req {
            *before = Some("z".into());
        }
        for query in [req, range_req(0, 1, None)] {
            assert!(exact_page(
                &handle(&hub, &conn, query).await,
                0,
                &[("a", "local", true)]
            ));
        }
        let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
    }

    async fn page_after_io(route: PageRoute) {
        let (hub, conn) = page_history(route, "disk");
        let _ = history_attach(&hub, &conn).await;
        let s = hub.session("s").expect("live");
        let (window, base, original) = {
            let mut st = s.lock();
            st.messages.push(text_row("u", "initial"));
            if route == PageRoute::Before {
                st.messages.push(text_row("z", "anchor"));
            }
            (
                st.window_start_seq,
                st.text_base.clone(),
                st.messages.clone(),
            )
        };
        let reset = || {
            let mut st = s.lock();
            st.window_start_seq = window;
            st.text_base = base.clone();
            st.messages.clone_from(&original);
            st.queue.clear();
            st.handoff_queue = None;
            st.closed = false;
        };
        let request = || match route {
            PageRoute::Range => range_req(2, u64::MAX, None),
            PageRoute::Before => before_req("z", Some(2)),
            PageRoute::Mixed => range_req(1, u64::MAX, None),
        };
        let pause = || {
            let (h, c, req) = (hub.clone(), conn.clone(), request());
            paused(
                "page-prefix-checked",
                async move { handle(&h, &c, req).await },
            )
        };
        let attempt = |change: fn(&mut SessionState)| {
            reset();
            let work = pause();
            change(&mut s.lock());
            work.finish()
        };
        assert!(page_gone(&attempt(|st| st.window_start_seq += 1)));
        assert!(page_gone(&attempt(
            |st| st.text_base = crate::store::TextBase::fresh()
        )));
        assert!(page_gone(&attempt(|st| st.closed = true)));
        assert!(page_gone(&attempt(|st| st.messages.truncate(2))));
        assert!(page_gone(&attempt(|st| st.messages[2].id = "p".into())));
        assert!(page_gone(&attempt(|st| st.messages.swap(1, 2))));
        assert!(page_gone(&attempt(|st| st
            .queue
            .push_back(text_row("u", "duplicate")))));
        if route == PageRoute::Before {
            assert!(page_gone(&attempt(|st| st
                .messages
                .insert(1, text_row("v", "shift")))));
            assert!(page_gone(&attempt(|st| {
                st.handoff_queue = Some(vec![st.messages[3].clone()].into());
            })));
        }
        if route == PageRoute::Mixed {
            assert!(page_gone(&attempt(|st| st
                .messages
                .push(text_row("d", "disk name")))));
            assert!(page_gone(&attempt(|st| {
                st.handoff_queue = Some(vec![text_row("d", "shadow")].into());
            })));
        }

        let rows = [
            ("d", "disk", true),
            ("c", "summary", false),
            ("t", "new", true),
            ("u", "initial", false),
        ];
        let (start, offset) = if route == PageRoute::Mixed {
            (1, 0)
        } else {
            (2, 2)
        };
        let appended = attempt(|st| st.messages.push(text_row("v", "after")));
        assert!(exact_page(&appended, start, &rows[offset..]));
        let updated = attempt(|st| {
            let Part::Text { text, .. } = &mut st.messages[2].parts[0] else {
                panic!("text")
            };
            *text = "updated".into();
            st.queue.push_back(text_row("q", "unrelated"));
            st.handoff_queue = Some(vec![st.messages[2].clone()].into());
        });
        let mut expected = rows;
        expected[3].1 = "updated";
        assert!(exact_page(&updated, start, &expected[offset..]));

        // A growing body cannot silently drop a previously proven row.
        reset();
        let (touch, outside) = if route == PageRoute::Before {
            (2, 1)
        } else {
            (1, 2)
        };
        let long = "a".repeat(crate::session::PAGE_BYTES);
        let work = pause();
        {
            let mut st = s.lock();
            let Part::Text { text, .. } = &mut st.messages[touch].parts[0] else {
                panic!("text")
            };
            text.clone_from(&long);
        }
        assert!(page_gone(&work.finish()));

        // Conversely, shortening the touching row would now include unproven p.
        // The mixed projection must reach t (d alone would never hit this gate).
        s.lock().messages[outside] = text_row("p", "occupied");
        let capped = handle(&hub, &conn, request()).await;
        assert!(match route {
            PageRoute::Range => exact_page(&capped, 2, &[("t", &long, true)]),
            PageRoute::Before => exact_page(&capped, 3, &[("u", &long, false)]),
            PageRoute::Mixed => exact_page(&capped, 1, &[rows[0], rows[1], ("t", &long, true)]),
        });
        let work = pause();
        s.lock().messages[touch] = original[touch].clone();
        assert!(page_gone(&work.finish()));
        if route == PageRoute::Mixed {
            // Even an ID outside the byte cap remains in the disk-read race fence.
            s.lock().messages[touch] = text_row("t", &long);
            let work = pause();
            s.lock().messages[outside] = text_row("v", "other");
            assert!(page_gone(&work.finish()));
        }

        reset();
        let work = pause();
        let replacement =
            Session::new(s.info(), original.clone(), Default::default(), false, false);
        {
            let mut st = replacement.lock();
            st.window_start_seq = window;
            st.text_base = base.clone();
        }
        assert!(
            hub.remove_session("s")
                .is_some_and(|old| Arc::ptr_eq(&old, &s))
        );
        hub.insert_session(replacement);
        assert!(page_gone(&work.finish()));
        assert!(exact_page(
            &handle(&hub, &conn, request()).await,
            start,
            &rows[offset..]
        ));
        assert!(hub.store.close().is_ok());
        assert!(page_gone(&handle(&hub, &conn, request()).await));
        assert!(exact_page(
            &handle(&hub, &conn, range_req(1, 1, None)).await,
            1,
            &[]
        ));
        let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
    }

    #[tokio::test]
    async fn page_proof_rechecks_after_io() {
        for route in [PageRoute::Range, PageRoute::Before, PageRoute::Mixed] {
            page_after_io(route).await;
        }
    }

    #[tokio::test]
    async fn live_and_queued_bindings_require_the_whole_prefix() {
        use MessageSource::{Compaction, Human};
        let (hub, conn) = history_hub(&[
            ("p", Human, "prefix"),
            ("c", Compaction, "summary"),
            ("t", Human, "tail"),
        ]);
        let _ = history_attach(&hub, &conn).await;
        let s = hub.session("s").expect("live");
        let mut queued = s.lock().messages[1].clone();
        queued.id = "p".into();
        s.lock().queue.push_back(queued.clone());
        assert!(
            matches!(get_image(&hub, &conn, "s".into(), "p:1:0".into()).await,
            Err(e) if e.message == IMAGE_GONE && e.code.is_none())
        );
        assert!(
            messages(&hub, "s".into(), None, Some(0), Some(1), None)
                .await
                .is_err()
        );
        assert!(remove_queued(&hub, &conn, "s", "p").await.is_err());
        {
            let mut st = s.lock();
            assert!(st.queue.len() == 1);
            st.queue.clear();
            st.messages.push(queued.clone());
        }
        // t itself is unique; a later unsaved message would delete a collision.
        assert!(
            matches!(undo(&hub, &conn, "s".into(), Some("t".into())).await,
            Err(e) if e.message == UNDO_CHANGED)
        );
        assert!(
            messages(&hub, "s".into(), Some("p".into()), None, None, None)
                .await
                .is_err()
        );
        {
            let mut st = s.lock();
            assert!(st.messages.len() == 3);
            st.messages.pop();
            queued.id = "q".into();
            st.queue.push_back(queued.clone());
        }
        assert!(
            get_image(&hub, &conn, "s".into(), "q:1:0".into())
                .await
                .is_ok()
        );
        let (h, c) = (hub.clone(), conn.clone());
        let withdraw = paused("queue-restored", async move {
            remove_queued(&h, &c, "s", "q").await
        });
        s.lock().handoff_queue = Some(vec![queued].into());
        assert!(
            !matches!(withdraw.finish(), Ok(v) if v["removed"] == true || v.get("images").is_some())
        );
        assert!(s.lock().queue.len() == 1);
        s.lock().handoff_queue = None;
        assert!(matches!(remove_queued(&hub, &conn, "s", "q").await,
            Ok(v) if v["removed"] == true && v["images"].as_array().is_some_and(|a| a.len() == 1)));
        assert!(
            matches!(remove_queued(&hub, &conn, "s", "q").await, Ok(v) if v["removed"] == false)
        );
        assert!(hub.store.flush().is_ok() && !s.lock().text_base.conflicted());
        let _ = conn.out.drain();
        let (h, c) = (hub.clone(), conn.clone());
        let pending = paused("undo-restored", async move {
            undo(&h, &c, "s".into(), None).await
        });
        {
            let db =
                rusqlite::Connection::open(&hub.store.path).unwrap_or_else(|_| panic!("fixture"));
            assert!(matches!(
                db.execute(
                    "UPDATE messages SET id='t' WHERE session_id='s' AND seq=0",
                    []
                ),
                Ok(1)
            ));
        }
        assert!(
            matches!(pending.finish(), Err(e) if e.message == UNDO_CHANGED && e.code.is_none())
        );
        assert!(s.lock().messages.len() == 2 && conn.out.drain().is_empty());
        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&hub.opts.data_dir);
    }

    #[tokio::test]
    async fn switch_invalidates_old_undo_target() {
        use crate::ops::tests::{Point, Probe, switch_fixture};
        use crate::ops::{SAVE_CONFLICT, SESSION_STOP_WAIT};
        use crate::store::final_probe::{Gate, Point as P, arm, pause};
        use ref_proto::{ServerFrame, SessionEvent as E, SessionStatus};
        use std::sync::atomic::Ordering::SeqCst;

        for rewrite in [false, true] {
            let (hub, s, conn) = switch_fixture(false).await;
            // Retain on loss of a watcher or a Close/Attach worker, separately
            // from the joined Undo thread. Only FixtureHub retires the store.
            let lifecycle = hub.task();
            let probe = Probe::install(&hub, None);
            let gate = |p| arm(&hub.store.path, &s.id, p);
            let exit = gate(P::WatchExit);
            let saves = || [P::LiveStart, P::Staged, P::Committed, P::AfterCleanup].map(gate);
            let events = || {
                assert!(
                    can_restore(&conn) && !conn.out.overflow.load(SeqCst),
                    "undo connection"
                );
                conn.out
                    .drain()
                    .into_iter()
                    .filter_map(|frame| match frame {
                        ServerFrame::Event { session_id, event } if session_id == s.id => {
                            Some(event)
                        }
                        ServerFrame::Event { .. } | ServerFrame::Toast { .. } => {
                            panic!("undo unexpected frame")
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            // Read the parent and full W=0 tail in one Store transaction. Never
            // install this read's base, or call this while FirstReceived is held.
            let saved = || {
                assert!(hub.store.flush().is_ok(), "undo FIFO");
                let loaded = hub
                    .store
                    .load_for_live(&s.id)
                    .unwrap_or_else(|_| panic!("undo stored history"));
                assert!(
                    loaded.p.window_start_seq == 0 && loaded.dup_anchor.is_none(),
                    "undo stored window"
                );
                json!(loaded.p)
            };
            let (base, seed) = {
                let st = s.lock();
                (st.text_base.clone(), json!(st.messages))
            };
            let draft = || {
                let st = s.lock();
                assert!(
                    same_live(&hub, &s, &st)
                        && matches!(hub.loadable_session(&s.id),
                    Ok(Some(now)) if Arc::ptr_eq(&s, &now))
                        && st.info.attached == 1
                        && st.info.status == SessionStatus::Idle
                        && st.info.busy_since.is_none()
                        && st.info.last_error.is_none()
                        && !st.stopped_by_user()
                        && st.run.is_none()
                        && st.last_run_id.is_none()
                        && st.agent_switch.is_some()
                        && st.queue.is_empty()
                        && !crate::ops::update_held(&hub, &s, &st),
                    "undo idle"
                );
                assert!(
                    Arc::ptr_eq(&base, &st.text_base)
                        && st.window_start_seq == 0
                        && base.floor() == 0
                        && base.id_floor() == 0
                        && !st.history_barrier
                        && st.dup_anchor.is_none()
                        && st
                            .messages
                            .iter()
                            .enumerate()
                            .all(|(i, m)| st.unique_mid(&m.id) == Some(MidLocation::Message(i))),
                    "undo positions"
                );
                st.persisted_locked().expect("undo draft")
            };
            let switch = |agent: &str| Request::SetAgent {
                session_id: s.id.clone(),
                agent: agent.into(),
            };
            let switched = |reply: Reply, agent: &str| {
                let p = draft();
                let info = s.info();
                assert!(
                    reply.is_ok_and(|v| v["session"] == json!(info))
                        && p.info.agent == agent
                        && !base.conflicted(),
                    "undo switch entry"
                );
                let [_, _, r] = p.messages.as_slice() else {
                    panic!("undo reminder position")
                };
                let body = format!(
                    "[Reminder] The user switched the agent from build to {agent}. Your instructions and available tools now \
                     come from the {agent} agent; where earlier messages conflict with them, follow the {agent} agent."
                );
                assert!(
                    json!(p.messages[..2]) == seed
                        && r.role == Role::User
                        && r.source == MessageSource::Reminder
                        && matches!(r.parts.as_slice(), [Part::Text { text, .. }] if text == &body),
                    "undo reminder"
                );
                let infos = if agent == "worker" { 2 } else { 1 };
                assert!(
                    matches!(events().as_slice(), [E::Message { message }, rest @ ..]
                    if json!(message) == json!(r) && rest.len() == infos
                        && rest.iter().all(|e| matches!(e, E::Info { info: i } if i == &info))),
                    "undo switch events"
                );
                p
            };

            let initial = saves();
            let b = switched(handle(&hub, &conn, switch("worker")).await, "worker");
            assert!(
                saved() == json!(b)
                    && initial.each_ref().map(Gate::count) == [1; 4]
                    && !base.conflicted()
                    && json!(draft()) == json!(b),
                "undo committed B"
            );
            drop(initial);

            let writes = saves();
            let received = rewrite.then(|| pause(&hub.store.path, "", P::FirstReceived));
            let req = Request::Undo {
                session_id: s.id.clone(),
                message_id: Some(b.messages[2].id.clone()),
            };
            let mark = hub.task();
            let (h, c) = (Arc::clone(&hub), conn.clone());
            let pending = paused("undo-restored", async move { handle(&h, &c, req).await });
            let change = if let Some(first) = received {
                assert!(
                    first.count() == 0 && json!(draft()) == json!(b),
                    "undo paused on B"
                );
                let next = switched(handle(&hub, &conn, switch("review")).await, "review");
                assert!(
                    first.reached(SESSION_STOP_WAIT / 2)
                        && first.count() == 1
                        && writes.each_ref().map(Gate::count) == [0; 4]
                        && !base.conflicted()
                        && b.messages[2].id == next.messages[2].id
                        && b.messages[2].time == next.messages[2].time,
                    "undo C received before execution"
                );
                Some((first, next))
            } else {
                None
            };

            // Both edits use shared tickets. No session guard across the join:
            // W=0 makes the second prefix_clear local, and FirstReceived is
            // before batch drain or any DB-side base lock.
            let result = pending.finish();
            mark.reaped();
            let mut conflict = false;
            if let Some((first, next)) = change {
                assert!(
                    result.is_err_and(|e| e.message == UNDO_CHANGED && e.code.is_none()),
                    "stale Undo"
                );
                assert!(
                    first.reached(Duration::ZERO)
                        && first.count() == 1
                        && !base.conflicted()
                        && writes.each_ref().map(Gate::count) == [0; 4]
                        && json!(draft()) == json!(next)
                        && events().is_empty(),
                    "stale Undo changed C"
                );

                // Separate persistence outcome, not the reason Undo failed. The
                // old binding rejects C; a successful rewrite must store all of C.
                first.release();
                let disk = saved();
                assert!(first.reached(Duration::ZERO), "undo DB gate expired");
                conflict = base.conflicted();
                let counts = writes.each_ref().map(Gate::count);
                if conflict {
                    assert!(
                        counts == [1, 0, 0, 1] && disk == json!(b),
                        "undo late conflict without intact B"
                    );
                    exit.wait().await;
                    assert!(
                        matches!(events().as_slice(), [E::Error { text }] if text == SAVE_CONFLICT),
                        "undo late save notice"
                    );
                } else {
                    assert!(
                        counts == [1; 4] && disk == json!(next) && events().is_empty(),
                        "undo C commit"
                    );
                }
                assert!(json!(draft()) == json!(next), "undo late draft loss");
            } else {
                assert!(
                    result.is_ok_and(|v| v == json!({ "text": "", "images": [] })),
                    "unchanged Undo"
                );
                let kept = draft();
                let info = s.info();
                assert!(
                    kept.info.agent == "worker"
                        && json!(kept.messages) == seed
                        && matches!(events().as_slice(), [E::Reset { messages, start_seq: 0, total_messages: 2,
                        more_before: false, .. }, E::Info { info: i }] if json!(messages) == seed && i == &info),
                    "unchanged Undo reset"
                );
                assert!(
                    saved() == json!(kept)
                        && writes.each_ref().map(Gate::count) == [1; 4]
                        && !base.conflicted(),
                    "undo truncation before Close"
                );
                drop(writes);
                let answered = gate(P::Answered);
                let close = Request::Close {
                    session_id: s.id.clone(),
                };
                assert!(
                    handle(&hub, &conn, close).await.is_ok()
                        && answered
                            .seen_before(1, Instant::now() + SESSION_STOP_WAIT)
                            .await
                        && hub.session(&s.id).is_none()
                        && matches!(events().as_slice(), [E::Closed]),
                    "undo Close"
                );
                let reply = handle(&hub, &conn, attach_req(&s, true))
                    .await
                    .unwrap_or_else(|_| panic!("undo Attach"));
                let snap: SessionSnapshot = serde_json::from_value(reply["snapshot"].clone())
                    .unwrap_or_else(|_| panic!("undo snapshot"));
                let new = hub.session(&s.id).expect("undo reopened");
                assert!(
                    !Arc::ptr_eq(&new, &s)
                        && snap.info == new.info()
                        && snap.info.agent == "worker"
                        && snap.start_seq == 0
                        && !snap.more_before
                        && snap.total_messages == 2
                        && snap.queued.is_empty()
                        && json!(snap.messages) == seed
                        && saved() == json!(kept)
                        && probe.count(Point::WorkerDone) == 2
                        && matches!(events().as_slice(), [E::Info { info }] if info == &snap.info),
                    "undo reopened history"
                );
                let st = new.lock();
                assert!(
                    !Arc::ptr_eq(&base, &st.text_base)
                        && !st.text_base.conflicted()
                        && !base.conflicted()
                        && st.agent_switch.is_none()
                        && json!(st.messages) == seed,
                    "undo reopened generation"
                );
            }

            hub.remove_conn(conn.id);
            hub.shutdown.cancel();
            let exits = if rewrite { 1 } else { 2 };
            assert!(
                exit.seen_before(exits, Instant::now() + SESSION_STOP_WAIT)
                    .await
                    && probe.count(Point::WatchEnter) == exits - 1
                    && probe.count(Point::WatchReady) == usize::from(conflict)
                    && probe.count(Point::WatchDone) == usize::from(conflict)
                    && !probe.expired.load(SeqCst),
                "undo watcher retirement"
            );
            lifecycle.reaped();
        }
    }

    #[tokio::test]
    async fn finished_tool_bindings_recheck_original_slot_and_authority() {
        let (hub, s) = fixture(false).await;
        let conn = hub.add_conn();
        conn.lock().hello = true;
        let path = hub.opts.data_dir.join("spec.md");
        assert!(std::fs::write(&path, "fixture").is_ok());
        let path = dunce::canonicalize(path)
            .unwrap_or_else(|_| panic!("fixture"))
            .to_string_lossy()
            .into_owned();
        let tool: Part = serde_json::from_value(json!({
            "type": "tool", "call_id": "call", "name": "create_session", "state": "done",
            "meta": { "goal_files": [path] }, "images": [{ "mime": "image/png", "data": "AQ==" }]
        }))
        .unwrap_or_else(|_| panic!("tool"));
        let mut m = crate::session::new_message(Role::Assistant, MessageSource::Human, vec![tool]);
        m.id = "answer".into();
        s.lock().messages.push(m.clone());
        let read = || {
            get_goal_file(
                &hub,
                s.id.clone(),
                "answer".into(),
                "call".into(),
                path.clone(),
            )
        };
        assert!(read().await.is_ok());
        let (h, sid, p) = (hub.clone(), s.id.clone(), path.clone());
        let pending = paused("goal-read", async move {
            get_goal_file(&h, sid, "answer".into(), "call".into(), p).await
        });
        s.lock().messages.push(m);
        assert!(matches!(pending.finish(), Err(e) if e.message == TOOL_GONE));
        assert!(matches!(read().await, Err(e) if e.message == TOOL_GONE));
        s.lock().messages.pop();
        assert!(
            get_image(&hub, &conn, s.id.clone(), "answer:0:0".into())
                .await
                .is_ok()
        );
        let (h, c, sid) = (hub.clone(), conn.clone(), s.id.clone());
        let image = paused("image-resolved", async move {
            get_image(&h, &c, sid, "answer:0:0".into()).await
        });
        if let Part::Tool { images, .. } = &mut s.lock().messages[1].parts[0] {
            images[0].size = Some(1); // outward bytes are unchanged
        }
        assert!(matches!(image.finish(), Err(e) if e.message == IMAGE_GONE && e.code.is_none()));
    }

    #[tokio::test]
    async fn attach_and_undo_succeed_with_corrupt_history_row() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("ref-api-corrupt-{}", crate::util::random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        let hub = Hub::new(opts);

        let mk_msg = |id: &str, src: MessageSource, text: &str| Message {
            id: id.into(),
            role: Role::User,
            time: 1,
            time_end: None,
            source: src,
            parts: vec![Part::Text {
                text: text.into(),
                time: 1,
            }],
            model: None,
            agent: None,
            usage: None,
            error: None,
            goal_context: None,
        };
        let info = SessionInfo {
            id: "ses_corrupt_api".into(),
            name: "corrupt-api".into(),
            title: String::new(),
            agent: "build".into(),
            model: Default::default(),
            cwd: "/tmp".into(),
            created_at: 1,
            updated_at: 2,
            status: ref_proto::SessionStatus::Idle,
            attached: 0,
            live: false,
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
        hub.store.save(crate::store::Persisted {
            info,
            messages: vec![
                mk_msg("m0", MessageSource::Human, "broken before compaction"),
                mk_msg("m1", MessageSource::Human, "kept human"),
                mk_msg("m2", MessageSource::Compaction, "summary"),
            ],
            reported: false,
            context_notice: false,
            model_explicit: false,
            window_start_seq: 0,
            force_persist: false,
        });
        hub.store.flush().unwrap();
        {
            let conn = rusqlite::Connection::open(&hub.store.path).unwrap();
            conn.execute(
                "UPDATE messages SET data = '{corrupt' WHERE session_id = 'ses_corrupt_api' AND seq = 0",
                [],
            )
            .unwrap();
        }

        let conn = hub.add_conn();
        conn.lock().hello = true;
        let snap = handle(
            &hub,
            &conn,
            Request::Attach {
                session_id: "ses_corrupt_api".into(),
                foreground: true,
                limit: None,
                goal: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(snap["snapshot"]["total_messages"], 3);
        assert_eq!(snap["snapshot"]["start_seq"], 2);
        assert_eq!(snap["snapshot"]["more_before"], true);
        let parsed_snap: SessionSnapshot =
            serde_json::from_value(snap["snapshot"].clone()).unwrap();
        assert!(parsed_snap.layout_metas.is_empty());
        assert!(
            snap["snapshot"]
                .get("layout_metas")
                .and_then(|v| v.as_array())
                .is_none_or(|a| a.is_empty())
        );

        // Undoing back across the compaction boundary finds m1 (seq 1) without failing on seq 0.
        let undone = handle(
            &hub,
            &conn,
            Request::Undo {
                session_id: "ses_corrupt_api".into(),
                message_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(undone["text"], "kept human");

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn attach_and_reset_report_last_compaction_seq() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!(
                "ref-api-compaction-seq-{}",
                crate::util::random_hex(8)
            ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        let hub = Hub::new(opts);

        let mk_msg = |id: &str, src: MessageSource, text: &str| Message {
            id: id.into(),
            role: Role::User,
            time: 1,
            time_end: None,
            source: src,
            parts: vec![Part::Text {
                text: text.into(),
                time: 1,
            }],
            model: None,
            agent: None,
            usage: None,
            error: None,
            goal_context: None,
        };
        let mk_info = |id: &str, name: &str| SessionInfo {
            id: id.into(),
            name: name.into(),
            title: String::new(),
            agent: "build".into(),
            model: Default::default(),
            cwd: "/tmp".into(),
            created_at: 1,
            updated_at: 2,
            status: ref_proto::SessionStatus::Idle,
            attached: 0,
            live: false,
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

        let mut compacted_msgs = vec![
            mk_msg("m0", MessageSource::Human, "before compaction"),
            mk_msg("m1", MessageSource::Compaction, "summary"),
        ];
        for i in 2..=105 {
            compacted_msgs.push(mk_msg(
                &format!("m{i}"),
                MessageSource::Human,
                &format!("msg {i}"),
            ));
        }
        hub.store.save(crate::store::Persisted {
            info: mk_info("ses_compacted_api", "compacted-api"),
            messages: compacted_msgs,
            reported: false,
            context_notice: false,
            model_explicit: false,
            window_start_seq: 0,
            force_persist: false,
        });
        hub.store.save(crate::store::Persisted {
            info: mk_info("ses_uncompacted_api", "uncompacted-api"),
            messages: vec![
                mk_msg("u0", MessageSource::Human, "first"),
                mk_msg("u1", MessageSource::Human, "second"),
            ],
            reported: false,
            context_notice: false,
            model_explicit: false,
            window_start_seq: 0,
            force_persist: false,
        });
        hub.store.flush().unwrap();

        let conn = hub.add_conn();
        conn.lock().hello = true;

        // Compacted session: compaction at seq 1 is earlier than tail-page start_seq (6).
        let snap = handle(
            &hub,
            &conn,
            Request::Attach {
                session_id: "ses_compacted_api".into(),
                foreground: true,
                limit: None,
                goal: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(snap["snapshot"]["total_messages"], 106);
        assert_eq!(snap["snapshot"]["start_seq"], 6);
        assert_eq!(snap["snapshot"]["last_compaction_seq"], 1);
        let parsed_snap: SessionSnapshot =
            serde_json::from_value(snap["snapshot"].clone()).unwrap();
        assert_eq!(parsed_snap.last_compaction_seq, Some(1));

        // Reset (via Undo) also reports last_compaction_seq == Some(1) even when start_seq > 1.
        let _ = conn.out.drain();
        handle(
            &hub,
            &conn,
            Request::Undo {
                session_id: "ses_compacted_api".into(),
                message_id: Some("m105".into()),
            },
        )
        .await
        .unwrap();
        let reset_event = conn
            .out
            .drain()
            .into_iter()
            .find_map(|f| match f {
                ref_proto::ServerFrame::Event { event, .. }
                    if matches!(event, ref_proto::SessionEvent::Reset { .. }) =>
                {
                    Some(event)
                }
                _ => None,
            })
            .expect("reset event");
        match &reset_event {
            ref_proto::SessionEvent::Reset {
                start_seq,
                last_compaction_seq,
                ..
            } => {
                assert_eq!(*start_seq, 5);
                assert_eq!(*last_compaction_seq, Some(1));
            }
            other => panic!("not reset: {other:?}"),
        }
        let reset_val = serde_json::to_value(&reset_event).unwrap();
        assert_eq!(reset_val["last_compaction_seq"], 1);

        // Uncompacted session: Attach and Reset both return None and omit the field on the wire.
        let uncomp_snap = handle(
            &hub,
            &conn,
            Request::Attach {
                session_id: "ses_uncompacted_api".into(),
                foreground: true,
                limit: None,
                goal: None,
            },
        )
        .await
        .unwrap();
        assert!(uncomp_snap["snapshot"].get("last_compaction_seq").is_none());
        let parsed_uncomp: SessionSnapshot =
            serde_json::from_value(uncomp_snap["snapshot"].clone()).unwrap();
        assert_eq!(parsed_uncomp.last_compaction_seq, None);

        let _ = conn.out.drain();
        handle(
            &hub,
            &conn,
            Request::Undo {
                session_id: "ses_uncompacted_api".into(),
                message_id: Some("u1".into()),
            },
        )
        .await
        .unwrap();
        let uncomp_reset = conn
            .out
            .drain()
            .into_iter()
            .find_map(|f| match f {
                ref_proto::ServerFrame::Event { event, .. }
                    if matches!(event, ref_proto::SessionEvent::Reset { .. }) =>
                {
                    Some(event)
                }
                _ => None,
            })
            .expect("uncompacted reset event");
        match &uncomp_reset {
            ref_proto::SessionEvent::Reset {
                last_compaction_seq,
                ..
            } => assert_eq!(*last_compaction_seq, None),
            other => panic!("not reset: {other:?}"),
        }
        let uncomp_reset_val = serde_json::to_value(&uncomp_reset).unwrap();
        assert!(uncomp_reset_val.get("last_compaction_seq").is_none());

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn closing_or_deleting_live_session_broadcasts_history_changed() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!(
                "ref-api-close-history-{}",
                crate::util::random_hex(8)
            ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        let hub = Hub::new(opts);

        for id in ["ses_close_history", "ses_delete_history"] {
            hub.store.save(crate::store::Persisted {
                info: SessionInfo {
                    id: id.into(),
                    name: id.into(),
                    title: String::new(),
                    agent: "build".into(),
                    model: Default::default(),
                    cwd: "/tmp".into(),
                    created_at: 1,
                    updated_at: 2,
                    status: ref_proto::SessionStatus::Idle,
                    attached: 0,
                    live: false,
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
                messages: vec![Message {
                    id: "m0".into(),
                    role: Role::User,
                    time: 1,
                    time_end: None,
                    source: MessageSource::Human,
                    parts: vec![Part::Text {
                        text: "hello".into(),
                        time: 1,
                    }],
                    model: None,
                    agent: None,
                    usage: None,
                    error: None,
                    goal_context: None,
                }],
                reported: false,
                context_notice: false,
                model_explicit: false,
                window_start_seq: 0,
                force_persist: false,
            });
        }
        hub.store.flush().unwrap();

        let conn = hub.add_conn();
        conn.lock().hello = true;
        let history_changed_count = || {
            conn.out
                .drain()
                .iter()
                .filter(|f| matches!(f, ref_proto::ServerFrame::HistoryChanged { .. }))
                .count()
        };

        for (session_id, closes_with_delete) in
            [("ses_close_history", false), ("ses_delete_history", true)]
        {
            handle(
                &hub,
                &conn,
                Request::Attach {
                    session_id: session_id.into(),
                    foreground: true,
                    limit: None,
                    goal: None,
                },
            )
            .await
            .unwrap();
            assert!(hub.session(session_id).is_some());
            let _ = conn.out.drain();

            let request = if closes_with_delete {
                Request::Delete {
                    session_id: session_id.into(),
                }
            } else {
                Request::Close {
                    session_id: session_id.into(),
                }
            };
            handle(&hub, &conn, request).await.unwrap();

            // Delete announces twice: once when closed, once after the store row is gone.
            let expected = if closes_with_delete { 2 } else { 1 };
            assert_eq!(history_changed_count(), expected, "{session_id}");
        }

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn history_changed_broadcasts_exact_change_total_and_closed_at_lifecycle() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!(
                "ref-api-history-delta-{}",
                crate::util::random_hex(8)
            ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        let hub = Hub::new(opts);

        let mk_persisted = |id: &str, updated_at: i64| crate::store::Persisted {
            info: SessionInfo {
                id: id.into(),
                name: id.into(),
                title: String::new(),
                agent: "build".into(),
                model: Default::default(),
                cwd: "/tmp".into(),
                created_at: 1,
                updated_at,
                status: ref_proto::SessionStatus::Idle,
                attached: 0,
                live: false,
                parent: None,
                must_report: false,
                context: Default::default(),
                todos: Vec::new(),
                busy_since: None,
                last_error: None,
                pinned_at: None,
                closed_at: Some(updated_at),
                goal: None,
            },
            messages: vec![Message {
                id: "m0".into(),
                role: Role::User,
                time: 1,
                time_end: None,
                source: MessageSource::Human,
                parts: vec![Part::Text {
                    text: "hello".into(),
                    time: 1,
                }],
                model: None,
                agent: None,
                usage: None,
                error: None,
                goal_context: None,
            }],
            reported: false,
            context_notice: false,
            model_explicit: false,
            window_start_seq: 0,
            force_persist: false,
        };
        hub.store.save(mk_persisted("ses_h1", 100));
        hub.store.save(mk_persisted("ses_h2", 200));
        hub.store.flush().unwrap();

        let conn = hub.add_conn();
        conn.lock().hello = true;
        let take_history_frames = || -> Vec<(Option<HistoryChange>, Option<usize>)> {
            conn.out
                .drain()
                .into_iter()
                .filter_map(|f| match f {
                    ref_proto::ServerFrame::HistoryChanged { change, total } => {
                        Some((change, total))
                    }
                    _ => None,
                })
                .collect()
        };

        // Attaching clears closed_at without mutating updated_at and persists it.
        handle(
            &hub,
            &conn,
            Request::Attach {
                session_id: "ses_h1".into(),
                foreground: true,
                limit: None,
                goal: None,
            },
        )
        .await
        .unwrap();
        let live_h1 = hub.session("ses_h1").unwrap();
        assert_eq!(live_h1.info().closed_at, None);
        assert_eq!(live_h1.info().updated_at, 100);
        hub.store.flush().unwrap();
        assert_eq!(hub.store.load("ses_h1").unwrap().info.closed_at, None);
        let _ = conn.out.drain();

        // Closing sets closed_at without mutating updated_at and broadcasts Upserted + total=2.
        handle(
            &hub,
            &conn,
            Request::Close {
                session_id: "ses_h1".into(),
            },
        )
        .await
        .unwrap();
        let frames = take_history_frames();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1, Some(2));
        match &frames[0].0 {
            Some(HistoryChange::Upserted { session }) => {
                assert_eq!(session.id, "ses_h1");
                assert_eq!(session.updated_at, 100);
                assert!(session.closed_at.is_some());
            }
            other => panic!("expected Upserted, got {other:?}"),
        }
        assert_eq!(hub.store.load("ses_h1").unwrap().info.updated_at, 100);
        assert!(hub.store.load("ses_h1").unwrap().info.closed_at.is_some());

        // Pinning a history session broadcasts Pinned + total=2.
        handle(
            &hub,
            &conn,
            Request::SetPinned {
                session_id: "ses_h2".into(),
                pinned: true,
            },
        )
        .await
        .unwrap();
        let frames = take_history_frames();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1, Some(2));
        match &frames[0].0 {
            Some(HistoryChange::Pinned { session }) => {
                assert_eq!(session.id, "ses_h2");
                assert!(session.pinned_at.is_some());
            }
            other => panic!("expected Pinned, got {other:?}"),
        }

        // Deleting a history-only session broadcasts Deleted + total=1.
        handle(
            &hub,
            &conn,
            Request::Delete {
                session_id: "ses_h2".into(),
            },
        )
        .await
        .unwrap();
        let frames = take_history_frames();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].1, Some(1));
        assert_eq!(
            frames[0].0,
            Some(HistoryChange::Deleted {
                session_id: "ses_h2".into(),
            })
        );

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_history_page_matches_full_sort_across_all_offsets() {
        let info = |id: &str, updated_at: i64, pinned_at: Option<i64>, live: bool| SessionInfo {
            id: id.into(),
            name: id.into(),
            title: String::new(),
            agent: "build".into(),
            model: ref_proto::ModelRef::default(),
            cwd: "/work".into(),
            created_at: 1,
            updated_at,
            status: ref_proto::SessionStatus::Idle,
            attached: 0,
            live,
            parent: None,
            must_report: false,
            context: ref_proto::ContextUsage::default(),
            todos: Vec::new(),
            busy_since: None,
            last_error: None,
            pinned_at,
            closed_at: None,
            goal: None,
        };
        let mut live_items = vec![
            info("l_pin", 10, Some(900), true),
            info("l_high", 80, None, true),
            info("l_tie_b", 50, None, true),
            info("l_low", 20, None, true),
        ];
        live_items.sort_by(cmp_history);
        let mut db_items = vec![
            info("d_pin", 5, Some(700), false),
            info("d_top", 90, None, false),
            info("d_tie_c", 50, None, false),
            info("d_tie_a", 50, None, false),
            info("d_mid", 30, None, false),
            info("d_old", 10, None, false),
        ];
        db_items.sort_by(cmp_history);
        let mut expected = live_items.clone();
        expected.extend(db_items.clone());
        expected.sort_by(cmp_history);
        let expected_ids: Vec<&str> = expected.iter().map(|s| s.id.as_str()).collect();
        let total = expected.len();

        for limit in [1usize, 2, 3, 4, 15] {
            for offset in 0..=(total + 2) {
                let k = offset.min(live_items.len());
                let db_offset = offset - k;
                let db_limit = limit.saturating_add(k);
                let db_slice: Vec<SessionInfo> = db_items
                    .iter()
                    .skip(db_offset)
                    .take(db_limit)
                    .cloned()
                    .collect();
                let page = if offset >= total {
                    Vec::new()
                } else {
                    merge_history_page(live_items.clone(), db_slice, offset, limit)
                };
                let got_ids: Vec<&str> = page.iter().map(|s| s.id.as_str()).collect();
                let end = (offset + limit).min(total);
                let exp = if offset >= total {
                    &[][..]
                } else {
                    &expected_ids[offset..end]
                };
                assert_eq!(got_ids, exp, "offset={offset} limit={limit}");
            }
        }
    }
}
