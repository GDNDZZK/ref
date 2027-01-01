//! Stash groups and session suspend/resume service.

use crate::api::ApiError;
use crate::hub::{CloseBatch, Hub};
use crate::session::{Session, user_message};
use crate::store::RawGroup;
use crate::update::SessionEdit;
use ref_proto::{Message, MessageSource, SessionStatus, StashGroup, StashMember};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StashResumeKind {
    None,
    Continue,
    Reprompt { wait_kind: String, detail: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StashedResume {
    kind: StashResumeKind,
    #[serde(default)]
    pub(crate) pending_queue: Vec<Message>,
}

#[derive(Serialize)]
struct StashedResumeRef<'a> {
    kind: &'a StashResumeKind,
    pending_queue: &'a std::collections::VecDeque<Message>,
}

fn collect_queue_attachment_keys(
    queue: &std::collections::VecDeque<Message>,
) -> Result<Vec<crate::attachments::Key>, ApiError> {
    let mut keys = Vec::new();
    for m in queue {
        for part in &m.parts {
            match part {
                ref_proto::Part::Image { image, .. } => {
                    if let Some(key) = crate::attachments::Key::parse(image)
                        .map_err(|f| ApiError::from(f.message()))?
                    {
                        keys.push(key);
                    }
                }
                ref_proto::Part::Tool { images, .. } => {
                    for image in images {
                        if let Some(key) = crate::attachments::Key::parse(image)
                            .map_err(|f| ApiError::from(f.message()))?
                        {
                            keys.push(key);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(goal) = &m.goal_context {
            for image in &goal.images {
                if let Some(key) = crate::attachments::Key::parse(image)
                    .map_err(|f| ApiError::from(f.message()))?
                {
                    keys.push(key);
                }
            }
        }
    }
    Ok(keys)
}

fn default_group_name() -> String {
    format!("Stash {}", chrono::Local::now().format("%Y-%m-%d %H:%M"))
}

fn normalize_group_name(name: Option<String>) -> String {
    name.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    })
    .unwrap_or_else(default_group_name)
}

fn hydrate_groups(hub: &Hub, raw: Vec<RawGroup>) -> Vec<StashGroup> {
    raw.into_iter()
        .map(|g| StashGroup {
            id: g.id,
            name: g.name,
            locked: g.locked,
            created_at: g.created_at,
            updated_at: g.updated_at,
            members: g
                .members
                .into_iter()
                .map(|(session_id, position, mut info)| {
                    if let Some(s) = hub.session(&session_id) {
                        info = s.info();
                    } else {
                        info.live = false;
                        info.attached = 0;
                        info.status = SessionStatus::Idle;
                    }
                    StashMember {
                        session_id,
                        position,
                        info,
                    }
                })
                .collect(),
        })
        .collect()
}

pub(crate) async fn list_groups_hydrated(hub: &Arc<Hub>) -> Result<Vec<StashGroup>, ApiError> {
    let store = hub.store.clone();
    let raw = tokio::task::spawn_blocking(move || store.list_groups_raw())
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
    Ok(hydrate_groups(hub, raw))
}

const RETRY: &str = "Session stash unavailable; check storage and restart before retrying.";

fn in_edit<T: Send + 'static>(
    edit: &Arc<SessionEdit>,
    work: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    let ticket = edit.clone();
    tokio::task::spawn_blocking(move || {
        let _ticket = ticket;
        work()
    })
}

async fn stash_live_session<'a>(
    hub: &'a Arc<Hub>,
    s: &Arc<Session>,
    edit: &Arc<SessionEdit>,
    batch: &mut CloseBatch<'a>,
) -> Result<(), ApiError> {
    if !crate::store::valid_id(&s.id) {
        return Err(ApiError::from(format!("Invalid session id: {}", s.id)));
    }

    let attachment_keys = {
        let st = s.lock();
        if st.text_base.conflicted()
            || st.closed
            || crate::ops::update_held(hub, s, &st)
            || hub.shutdown.is_cancelled()
            || !hub.session(&s.id).is_some_and(|live| Arc::ptr_eq(&live, s))
        {
            return Err(ApiError::from(RETRY));
        }
        collect_queue_attachment_keys(&st.queue)?
    };
    if !attachment_keys.is_empty() {
        let store = hub.store.clone();
        in_edit(edit, move || -> Result<(), String> {
            let depot = store.attachments()?;
            for key in &attachment_keys {
                depot.read(key).map_err(|f| f.message())?;
            }
            Ok(())
        })
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
    }

    let (resume_json, pending_queue, held_queue, prev_force) = {
        let mut st = s.lock();
        if st.text_base.conflicted()
            || st.closed
            || crate::ops::update_held(hub, s, &st)
            || hub.shutdown.is_cancelled()
            || !hub.session(&s.id).is_some_and(|live| Arc::ptr_eq(&live, s))
        {
            return Err(ApiError::from(RETRY));
        }
        let kind = match &st.info.status {
            SessionStatus::Idle => StashResumeKind::None,
            SessionStatus::Busy
            | SessionStatus::Running
            | SessionStatus::Retrying { .. }
            | SessionStatus::Compacting => StashResumeKind::Continue,
            SessionStatus::WaitingPermission => {
                let tools: Vec<&str> = st.perms.iter().map(|p| p.request.tool.as_str()).collect();
                let detail = if tools.is_empty() {
                    "permission".to_string()
                } else {
                    tools.join(", ")
                };
                StashResumeKind::Reprompt {
                    wait_kind: "permission".into(),
                    detail,
                }
            }
            SessionStatus::WaitingQuestion => {
                let headers: Vec<&str> = st
                    .questions
                    .iter()
                    .flat_map(|q| q.request.questions.iter().map(|qq| qq.header.as_str()))
                    .collect();
                let detail = if headers.is_empty() {
                    "question".to_string()
                } else {
                    headers.join(", ")
                };
                StashResumeKind::Reprompt {
                    wait_kind: "question".into(),
                    detail,
                }
            }
        };
        let resume_json = serde_json::to_string(&StashedResumeRef {
            kind: &kind,
            pending_queue: &st.queue,
        })
        .map_err(|e| ApiError::from(e.to_string()))?;
        let pending_queue: Vec<Message> = st.queue.drain(..).collect();
        let held_queue: Option<Arc<[Message]>> =
            (!pending_queue.is_empty()).then(|| Arc::from(pending_queue.as_slice()));
        if let Some(held) = &held_queue {
            st.handoff_queue = Some(held.clone());
            crate::engine::emit_queue(hub, s, &st);
        }
        let prev_force = st.force_persist;
        st.force_persist = true;
        (resume_json, pending_queue, held_queue, prev_force)
    };

    let stash_close = crate::ops::StashClose {
        resume_json,
        held_queue: held_queue.clone(),
    };
    if let Err(error) =
        crate::ops::close_in_batch(hub, s, edit, Some(batch), Some(stash_close)).await
    {
        let mut st = s.lock();
        if let Some(held) = &held_queue
            && st
                .handoff_queue
                .as_ref()
                .is_some_and(|cur| Arc::ptr_eq(cur, held))
        {
            st.handoff_queue = None;
        }
        if !st.closed && hub.session(&s.id).is_some_and(|live| Arc::ptr_eq(&live, s)) {
            st.force_persist = prev_force;
            if !pending_queue.is_empty() {
                for m in pending_queue.into_iter().rev() {
                    st.queue.push_front(m);
                }
                crate::engine::emit_queue(hub, s, &st);
            }
        }
        return Err(ApiError::from(error));
    }
    Ok(())
}

async fn prepare_group_members(
    hub: &Arc<Hub>,
    session_ids: &[String],
    stash_live: bool,
    edit: &Arc<SessionEdit>,
) -> Result<(), ApiError> {
    let mut batch = if stash_live {
        Some(hub.close_batch().await)
    } else {
        None
    };
    for sid in session_ids {
        prepare_session_for_group(hub, sid, batch.as_mut(), edit).await?;
    }
    Ok(())
}

async fn prepare_session_for_group<'a>(
    hub: &'a Arc<Hub>,
    session_id: &str,
    batch: Option<&mut CloseBatch<'a>>,
    edit: &Arc<SessionEdit>,
) -> Result<(), ApiError> {
    if !crate::store::valid_id(session_id) {
        return Err(ApiError::from(format!("Invalid session id: {session_id}")));
    }
    if let Some(s) = hub.session(session_id) {
        if let Some(batch) = batch {
            stash_live_session(hub, &s, edit, batch).await?;
        } else {
            let st = s.lock();
            if !crate::ops::persist_locked(hub, &s, &st, true) {
                return Err(ApiError::from(RETRY));
            }
        }
        return Ok(());
    }
    let store = hub.store.clone();
    let sid = session_id.to_string();
    let exists = tokio::task::spawn_blocking(move || store.exists(&sid))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?;
    if !exists {
        return Err(ApiError::from(format!("Session not found: {session_id}")));
    }
    Ok(())
}

async fn restore_session(
    hub: &Arc<Hub>,
    session_id: &str,
    group_id: &str,
    edit: &Arc<SessionEdit>,
) -> Result<bool, ApiError> {
    let store = hub.store.clone();
    let sid = session_id.to_string();
    let raw_resume = in_edit(edit, move || store.read_stashed_resume(&sid))
        .await
        .map_err(|e| {
            tracing::warn!(
                group = %group_id,
                session = %session_id,
                stage = "read_resume",
                error = %e,
                "stash restore failed"
            );
            ApiError::from(e.to_string())
        })?
        .map_err(|e| {
            tracing::warn!(
                group = %group_id,
                session = %session_id,
                stage = "read_resume",
                error = %e,
                "stash restore failed"
            );
            ApiError::from(e)
        })?;

    let resume = match raw_resume {
        None => None,
        Some(raw) => match serde_json::from_str::<StashedResume>(&raw) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::warn!(
                    group = %group_id,
                    session = %session_id,
                    stage = "decode_resume",
                    error = %e,
                    "corrupt stashed_resume; keeping stored value and group member"
                );
                return Err(ApiError::from(format!(
                    "Corrupt stashed resume for session {session_id}: {e}"
                )));
            }
        },
    };

    let (s, was_live) = if let Some(live) = hub.session(session_id) {
        let st = live.lock();
        if st.closed || st.text_base.conflicted() {
            tracing::warn!(
                group = %group_id,
                session = %session_id,
                stage = "check_live",
                "live session unavailable for stash restore"
            );
            return Err(ApiError::from(RETRY));
        }
        drop(st);
        (live, true)
    } else {
        let s = crate::ops::get_or_load(hub, session_id)
            .await
            .map_err(|e| {
                tracing::warn!(
                    group = %group_id,
                    session = %session_id,
                    stage = "load_session",
                    error = %e,
                    "stash restore failed"
                );
                ApiError::from(e)
            })?;
        (s, false)
    };

    let Some(resume) = resume else {
        return Ok(!was_live);
    };

    let (to_restore, hold, wait) = {
        let mut st = s.lock();
        if st.closed
            || st.text_base.conflicted()
            || crate::ops::update_held(hub, &s, &st)
            || !hub
                .session(&s.id)
                .is_some_and(|live| Arc::ptr_eq(&live, &s))
        {
            tracing::warn!(
                group = %group_id,
                session = %session_id,
                stage = "install_queue",
                "session unavailable before installing stashed queue"
            );
            return Err(ApiError::from(RETRY));
        }
        let mut to_restore: Vec<Message> = Vec::new();
        for m in resume.pending_queue {
            if !st.messages.iter().any(|existing| existing.id == m.id)
                && !st.queue.iter().any(|existing| existing.id == m.id)
                && !to_restore.iter().any(|existing| existing.id == m.id)
            {
                to_restore.push(m);
            }
        }
        let hold: Arc<[Message]> = Arc::from(to_restore.as_slice());
        st.handoff_queue = Some(hold.clone());
        let Some(snapshot) = st.persisted_locked() else {
            st.handoff_queue = None;
            st.text_base.mark_conflict();
            return Err(ApiError::from(RETRY));
        };
        let wait = match hub.store.save_checked(
            snapshot,
            st.text_base.clone(),
            crate::store::StashColumn::Clear,
        ) {
            Ok(w) => w,
            Err(e) => {
                st.handoff_queue = None;
                tracing::warn!(
                    group = %group_id,
                    session = %session_id,
                    stage = "clear_resume",
                    error = %e,
                    "clearing stashed_resume failed; session restore can be retried"
                );
                return Err(ApiError::from(format!(
                    "Failed to clear stashed resume for session {session_id}: {e}"
                )));
            }
        };
        (to_restore, hold, wait)
    };

    let deadline = tokio::time::Instant::now() + crate::ops::SESSION_STOP_WAIT;
    let receipt = in_edit(edit, move || {
        wait.wait(deadline.saturating_duration_since(tokio::time::Instant::now()))
    });
    let committed = match tokio::time::timeout_at(deadline, receipt).await {
        Ok(Ok(Ok(_))) => Ok(()),
        Ok(Ok(Err(e))) => Err(format!(
            "Failed to clear stashed resume for session {session_id}: {e}"
        )),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(RETRY.to_string()),
    };
    if let Err(err) = committed {
        let mut st = s.lock();
        if st
            .handoff_queue
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &hold))
        {
            st.handoff_queue = None;
            if !to_restore.is_empty() {
                crate::ops::persist_locked(hub, &s, &st, false);
            }
        }
        tracing::warn!(
            group = %group_id,
            session = %session_id,
            stage = "clear_resume",
            error = %err,
            "clearing stashed_resume failed; session restore can be retried"
        );
        return Err(ApiError::from(err));
    }

    {
        let mut st = s.lock();
        if st
            .handoff_queue
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, &hold))
        {
            st.handoff_queue = None;
        }
        let had_queue = !to_restore.is_empty();
        if !st.closed
            && hub
                .session(&s.id)
                .is_some_and(|live| Arc::ptr_eq(&live, &s))
        {
            for m in to_restore {
                if !st.messages.iter().any(|existing| existing.id == m.id)
                    && !st.queue.iter().any(|existing| existing.id == m.id)
                {
                    st.queue.push_back(m);
                }
            }
            if had_queue {
                crate::engine::emit_queue(hub, &s, &st);
            }
        }
    }

    let reminder = match resume.kind {
        StashResumeKind::None => None,
        StashResumeKind::Continue => Some(
            "[Reminder] This session was stashed while working and has been restored. Continue your work from where you left off."
                .to_string(),
        ),
        StashResumeKind::Reprompt { wait_kind, detail } => Some(format!(
            "[Reminder] This session was stashed while waiting for user input ({wait_kind}: {detail}). Re-issue the pending {wait_kind} request for confirmation without skipping it."
        )),
    };
    if let Some(text) = reminder {
        let msg = user_message(MessageSource::Reminder, text, vec![]);
        crate::engine::submit(hub, &s, msg);
    }
    Ok(true)
}

pub(crate) async fn list_groups(hub: &Arc<Hub>) -> Result<Value, ApiError> {
    let _guard = hub.stash_lock.lock().await;
    let groups = list_groups_hydrated(hub).await?;
    Ok(json!({ "groups": groups }))
}

pub(crate) async fn stash_all(hub: &Arc<Hub>, name: Option<String>) -> Result<Value, ApiError> {
    let edit = Arc::new(hub.update.session_edit().map_err(ApiError::from)?);
    let _guard = hub.stash_lock.lock().await;
    let mut batch = hub.close_batch().await;
    let mut live = hub.sessions();
    if live.is_empty() {
        let groups = list_groups_hydrated(hub).await?;
        return Ok(json!({ "group": Value::Null, "groups": groups }));
    }
    live.sort_by(|a, b| {
        let ai = a.info();
        let bi = b.info();
        ai.created_at.cmp(&bi.created_at).then(ai.id.cmp(&bi.id))
    });
    let group_id = format!("grp_{}", crate::util::random_hex(8));
    let group_name = normalize_group_name(name);
    let store = hub.store.clone();
    let gid = group_id.clone();
    in_edit(&edit, move || {
        store.create_group(gid, group_name, Vec::new())
    })
    .await
    .map_err(|e| ApiError::from(e.to_string()))?
    .map_err(ApiError::from)?;

    let mut added = 0usize;
    for s in live {
        let step: Result<(), ApiError> = async {
            stash_live_session(hub, &s, &edit, &mut batch).await?;
            let store = hub.store.clone();
            let gid = group_id.clone();
            let sid = s.id.clone();
            let pos = u32::try_from(added).ok();
            if let Err(e) = in_edit(&edit, move || store.add_to_group(gid, sid, pos, true))
                .await
                .map_err(|e| ApiError::from(e.to_string()))
                .and_then(|r| r.map_err(ApiError::from))
            {
                tracing::warn!(
                    group = %group_id,
                    session = %s.id,
                    error = %e.message,
                    "group membership failed; retaining stashed resume"
                );
                return Err(e);
            }
            Ok(())
        }
        .await;
        match step {
            Ok(()) => added += 1,
            Err(e) => {
                tracing::warn!(
                    group = %group_id,
                    session = %s.id,
                    added,
                    error = %e.message,
                    "stash_all failed"
                );
                drop(batch);
                if added == 0 {
                    let store = hub.store.clone();
                    let gid = group_id.clone();
                    match in_edit(&edit, move || store.delete_group(gid)).await {
                        Ok(Ok(_)) => {}
                        Ok(Err(err)) => {
                            tracing::warn!(
                                group = %group_id,
                                error = %err,
                                "empty stash group cleanup failed"
                            );
                        }
                        Err(err) => {
                            tracing::warn!(
                                group = %group_id,
                                error = %err,
                                "empty stash group cleanup task failed"
                            );
                        }
                    }
                } else if let Ok(groups) = list_groups_hydrated(hub).await {
                    hub.broadcast_groups_changed(groups);
                }
                return Err(e);
            }
        }
    }
    drop(batch);

    let groups = list_groups_hydrated(hub).await?;
    let group = groups.iter().find(|g| g.id == group_id).cloned();
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "group": group, "groups": groups }))
}

pub(crate) async fn create_group(
    hub: &Arc<Hub>,
    name: Option<String>,
    session_ids: Vec<String>,
    stash_live: bool,
) -> Result<Value, ApiError> {
    let edit = Arc::new(hub.update.session_edit().map_err(ApiError::from)?);
    let _guard = hub.stash_lock.lock().await;
    let mut dedup = Vec::new();
    for sid in session_ids {
        if !dedup.contains(&sid) {
            dedup.push(sid);
        }
    }
    prepare_group_members(hub, &dedup, stash_live, &edit).await?;
    let group_id = format!("grp_{}", crate::util::random_hex(8));
    let group_name = normalize_group_name(name);
    let store = hub.store.clone();
    let gid = group_id.clone();
    let raw = in_edit(&edit, move || store.create_group(gid, group_name, dedup))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    let group = groups
        .iter()
        .find(|g| g.id == group_id)
        .cloned()
        .ok_or_else(|| ApiError::from("Created stash group missing."))?;
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "group": group, "groups": groups }))
}

pub(crate) async fn rename_group(
    hub: &Arc<Hub>,
    group_id: String,
    name: String,
) -> Result<Value, ApiError> {
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::from("Group name cannot be empty."));
    }
    let _guard = hub.stash_lock.lock().await;
    let store = hub.store.clone();
    let raw = tokio::task::spawn_blocking(move || store.rename_group(group_id, name))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "groups": groups }))
}

pub(crate) async fn set_group_locked(
    hub: &Arc<Hub>,
    group_id: String,
    locked: bool,
) -> Result<Value, ApiError> {
    let _guard = hub.stash_lock.lock().await;
    let store = hub.store.clone();
    let raw = tokio::task::spawn_blocking(move || store.set_group_locked(group_id, locked))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "groups": groups }))
}

pub(crate) async fn delete_group(hub: &Arc<Hub>, group_id: String) -> Result<Value, ApiError> {
    let _guard = hub.stash_lock.lock().await;
    let store = hub.store.clone();
    let raw = tokio::task::spawn_blocking(move || store.delete_group(group_id))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "groups": groups }))
}

pub(crate) async fn add_to_group(
    hub: &Arc<Hub>,
    group_id: String,
    session_id: String,
    position: Option<u32>,
    stash_live: bool,
) -> Result<Value, ApiError> {
    let edit = Arc::new(hub.update.session_edit().map_err(ApiError::from)?);
    let _guard = hub.stash_lock.lock().await;
    let groups_before = list_groups_hydrated(hub).await?;
    if !groups_before.iter().any(|g| g.id == group_id) {
        return Err(ApiError::from(format!("Stash group not found: {group_id}")));
    }
    prepare_group_members(hub, std::slice::from_ref(&session_id), stash_live, &edit).await?;
    let store = hub.store.clone();
    in_edit(&edit, move || {
        store.add_to_group(group_id, session_id, position, false)
    })
    .await
    .map_err(|e| ApiError::from(e.to_string()))?
    .map_err(ApiError::from)?;
    let groups = list_groups_hydrated(hub).await?;
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "groups": groups }))
}

pub(crate) async fn move_group_member(
    hub: &Arc<Hub>,
    from_group_id: Option<String>,
    to_group_id: String,
    session_id: String,
    position: u32,
    stash_live: bool,
) -> Result<Value, ApiError> {
    let edit = Arc::new(hub.update.session_edit().map_err(ApiError::from)?);
    let _guard = hub.stash_lock.lock().await;
    let groups_before = list_groups_hydrated(hub).await?;
    if !groups_before.iter().any(|g| g.id == to_group_id) {
        return Err(ApiError::from(format!(
            "Stash group not found: {to_group_id}"
        )));
    }
    if let Some(from_id) = &from_group_id
        && from_id != &to_group_id
        && !groups_before.iter().any(|g| g.id == *from_id)
    {
        return Err(ApiError::from(format!("Stash group not found: {from_id}")));
    }
    prepare_group_members(hub, std::slice::from_ref(&session_id), stash_live, &edit).await?;
    let store = hub.store.clone();
    let raw = in_edit(&edit, move || {
        store.move_group_member(from_group_id, to_group_id, session_id, position)
    })
    .await
    .map_err(|e| ApiError::from(e.to_string()))?
    .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "groups": groups }))
}

pub(crate) async fn remove_from_group(
    hub: &Arc<Hub>,
    group_id: String,
    session_id: String,
) -> Result<Value, ApiError> {
    let _guard = hub.stash_lock.lock().await;
    let store = hub.store.clone();
    let raw = tokio::task::spawn_blocking(move || store.remove_from_group(group_id, session_id))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "groups": groups }))
}

pub(crate) async fn merge_groups(
    hub: &Arc<Hub>,
    source_group_id: String,
    target_group_id: String,
) -> Result<Value, ApiError> {
    let _guard = hub.stash_lock.lock().await;
    let store = hub.store.clone();
    let raw =
        tokio::task::spawn_blocking(move || store.merge_groups(source_group_id, target_group_id))
            .await
            .map_err(|e| ApiError::from(e.to_string()))?
            .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "groups": groups }))
}

pub(crate) async fn restore_group(hub: &Arc<Hub>, group_id: String) -> Result<Value, ApiError> {
    let edit = Arc::new(hub.update.session_edit().map_err(ApiError::from)?);
    let _guard = hub.stash_lock.lock().await;
    let groups_before = list_groups_hydrated(hub).await?;
    let group = groups_before
        .into_iter()
        .find(|g| g.id == group_id)
        .ok_or_else(|| ApiError::from(format!("Stash group not found: {group_id}")))?;

    let mut restored_ids = Vec::new();
    let mut consumed = std::collections::HashSet::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for m in &group.members {
        match restore_session(hub, &m.session_id, &group_id, &edit).await {
            Ok(restored) => {
                consumed.insert(m.session_id.clone());
                if restored {
                    restored_ids.push(m.session_id.clone());
                }
            }
            Err(err) => {
                tracing::warn!(
                    group = %group_id,
                    session = %m.session_id,
                    error = %err.message,
                    "stash group member restore failed"
                );
                failed.push((m.session_id.clone(), err.message));
            }
        }
    }

    let store = hub.store.clone();
    let gid = group_id.clone();
    let raw = in_edit(&edit, move || store.finish_restore_group(gid, consumed))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    if !failed.is_empty() {
        let summary = failed
            .iter()
            .map(|(sid, msg)| format!("{sid}: {msg}"))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ApiError::from(format!(
            "Failed to restore {} of {} session(s) in group {group_id}: {summary}",
            failed.len(),
            group.members.len()
        )));
    }
    Ok(json!({ "restored_ids": restored_ids, "groups": groups }))
}

pub(crate) async fn restore_group_member(
    hub: &Arc<Hub>,
    group_id: String,
    session_id: String,
) -> Result<Value, ApiError> {
    let edit = Arc::new(hub.update.session_edit().map_err(ApiError::from)?);
    let _guard = hub.stash_lock.lock().await;
    let groups_before = list_groups_hydrated(hub).await?;
    let group = groups_before
        .into_iter()
        .find(|g| g.id == group_id)
        .ok_or_else(|| ApiError::from(format!("Stash group not found: {group_id}")))?;
    if !group.members.iter().any(|m| m.session_id == session_id) {
        return Err(ApiError::from(format!(
            "Session {session_id} is not in group {group_id}."
        )));
    }

    let restored = restore_session(hub, &session_id, &group_id, &edit).await?;
    let store = hub.store.clone();
    let raw = in_edit(&edit, move || {
        store.finish_restore_group_member(group_id, session_id)
    })
    .await
    .map_err(|e| ApiError::from(e.to_string()))?
    .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    Ok(json!({ "restored": restored, "groups": groups }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_config::Config;
    use ref_proto::{ModelRef, ServerFrame, SessionInfo};

    fn test_hub(tag: &str) -> (Arc<Hub>, std::path::PathBuf) {
        let name = format!("ref-stash-test-{tag}-{}", crate::util::random_hex(8));
        let dir = crate::ops::tests::scratch_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        (Hub::new(opts), dir)
    }

    fn make_session(id: &str, created_at: i64) -> Arc<Session> {
        Session::new(
            SessionInfo {
                id: id.into(),
                name: id.into(),
                title: String::new(),
                agent: "build".into(),
                model: ModelRef::default(),
                cwd: "/tmp".into(),
                created_at,
                updated_at: created_at,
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
        )
    }

    fn directory_events(conn: &crate::hub::Conn) -> Vec<String> {
        conn.out
            .drain()
            .into_iter()
            .filter_map(|frame| match frame {
                ServerFrame::Sessions { sessions } => {
                    let ids = sessions.into_iter().map(|s| s.id).collect::<Vec<_>>();
                    Some(format!("live:{}", ids.join(",")))
                }
                ServerFrame::Event {
                    session_id,
                    event: ref_proto::SessionEvent::Closed,
                } => Some(format!("closed:{session_id}")),
                _ => None,
            })
            .collect()
    }

    async fn debounce() {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }

    #[tokio::test]
    async fn stash_publishes_only_final_directory_before_closed() {
        for all in [true, false] {
            let (hub, dir) = test_hub("batch");
            let fg = hub.add_conn();
            fg.lock().hello = true;
            fg.lock().fg.insert("a".into());
            let observer = hub.add_conn();
            observer.lock().hello = true;
            observer.lock().readonly = true;
            observer.lock().watch_all = true;
            hub.insert_session(make_session("a", 1));
            hub.insert_session(make_session("b", 2));
            if !all {
                hub.insert_session(make_session("keep", 3));
            }
            debounce().await;
            for c in [&fg, &observer] {
                assert_eq!(directory_events(c).len(), 1);
            }

            // A is already unlinked. Let the debounce expire before B closes.
            let h = hub.clone();
            let paused = crate::hub::tests::paused("announce", async move {
                if all {
                    stash_all(&h, None).await
                } else {
                    create_group(&h, None, vec!["a".into(), "b".into()], true).await
                }
            });
            debounce().await;
            assert!(directory_events(&observer).is_empty());
            assert!(directory_events(&fg).is_empty());
            paused.finish().unwrap();

            let live = if all { "live:" } else { "live:keep" };
            assert_eq!(directory_events(&fg), [live, "closed:a"]);
            assert_eq!(directory_events(&observer), [live, "closed:a", "closed:b"]);
            debounce().await;
            assert!(directory_events(&observer).is_empty());
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn single_close_publishes_survivor_before_closed() {
        let (hub, dir) = test_hub("single");
        let c = hub.add_conn();
        c.lock().hello = true;
        c.lock().watch_all = true;
        let a = make_session("a", 1);
        hub.insert_session(a.clone());
        hub.insert_session(make_session("b", 2));
        crate::ops::close_session(&hub, &a).await;
        assert_eq!(directory_events(&c), ["live:b", "closed:a"]);
        debounce().await;
        assert!(directory_events(&c).is_empty());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn same_directory_after_churn_still_clears_local_row() {
        let (hub, dir) = test_hub("churn");
        let c = hub.add_conn();
        c.lock().hello = true;
        hub.insert_session(make_session("keep", 1));
        debounce().await;
        assert_eq!(directory_events(&c), ["live:keep"]);
        hub.insert_session(make_session("x", 2));
        hub.remove_session("x").unwrap();
        debounce().await;
        assert_eq!(directory_events(&c), ["live:keep"]);
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn partial_restore_broadcasts_progress_and_keeps_failed_member() {
        let (hub, dir) = test_hub("restore");
        let c = hub.add_conn();
        c.lock().hello = true;
        hub.insert_session(make_session("a", 1));
        hub.insert_session(make_session("b", 2));
        let result = stash_all(&hub, None).await.unwrap();
        let gid = result["group"]["id"].as_str().unwrap().to_owned();
        c.out.drain();
        let busy = hub.begin_delete("b").unwrap();
        let err = restore_group(&hub, gid.clone()).await.unwrap_err();
        assert!(
            err.message.contains("Failed to restore 1 of 2") && err.message.contains("b"),
            "{err:?}"
        );
        assert!(hub.session("a").is_some() && hub.session("b").is_none());
        let groups = list_groups_hydrated(&hub).await.unwrap();
        assert_eq!(groups[0].members.len(), 1);
        assert_eq!(groups[0].members[0].session_id, "b");
        assert!(c.out.drain().iter().any(|f| matches!(f,
            ServerFrame::GroupsChanged { groups: sent } if sent == &groups)));
        drop(busy);
        restore_group(&hub, gid).await.unwrap();
        assert!(list_groups_hydrated(&hub).await.unwrap().is_empty());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn queued_attachment_survives_stash() {
        use crate::attachments::Key;
        use crate::attachments::tests::picture;
        let (hub, dir) = test_hub("attachment");
        let s = make_session("ses_image", 1);
        hub.insert_session(s.clone());
        let image = hub.store.attachments().unwrap().publish(picture()).unwrap();
        let key = Key::parse(&image).unwrap().unwrap();
        let queued = user_message(MessageSource::Human, "held".into(), vec![image]);
        s.lock().queue.push_back(queued.clone());
        let edit = Arc::new(hub.update.session_edit().unwrap());
        stash_live_session(&hub, &s, &edit, &mut hub.close_batch().await)
            .await
            .unwrap();
        drop(edit);
        assert!(hub.store.load(&s.id).unwrap().messages.is_empty());
        hub.store.close().unwrap();
        let store = crate::store::Store::new(dir.clone());
        assert!(store.attachments().unwrap().read(&key).is_ok());
        let json = store.read_stashed_resume(&s.id).unwrap().unwrap();
        assert_eq!(
            store.read_stashed_resume(&s.id).unwrap().as_deref(),
            Some(json.as_str())
        );
        let resume: StashedResume = serde_json::from_str(&json).unwrap();
        assert_eq!(resume.pending_queue[0].id, queued.id);
        store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn stash_all_failure_after_partial_progress_keeps_group_and_broadcasts() {
        let (hub, dir) = test_hub("partial");
        let conn = hub.add_conn();
        conn.lock().hello = true;
        let watcher = hub.add_conn();
        watcher.lock().hello = true;
        watcher.lock().watch_all = true;

        let ok = make_session("ses_ok", 1);
        // The invalid id fails preflight after `ses_ok` has closed.
        let bad = make_session("bad/id", 2);
        hub.insert_session(ok);
        hub.insert_session(bad);

        let err = stash_all(&hub, Some("Partial".into())).await.unwrap_err();
        assert!(err.message.contains("Invalid session id"), "{err:?}");

        let groups = list_groups_hydrated(&hub).await.unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "Partial");
        assert_eq!(groups[0].members.len(), 1);
        assert_eq!(groups[0].members[0].session_id, "ses_ok");

        let frames = conn.out.drain();
        assert_eq!(directory_events(&watcher), ["live:bad/id", "closed:ses_ok"]);
        assert!(
            frames.iter().any(|f| matches!(
                f,
                ServerFrame::GroupsChanged { groups }
                    if groups.len() == 1 && groups[0].members.len() == 1
            )),
            "expected GroupsChanged broadcast on partial failure"
        );

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stash_all_failure_before_any_member_deletes_empty_group() {
        let (hub, dir) = test_hub("empty-cleanup");
        let bad = make_session("bad/id", 1);
        hub.insert_session(bad);

        let err = stash_all(&hub, Some("Doomed".into())).await.unwrap_err();
        assert!(err.message.contains("Invalid session id"), "{err:?}");

        let groups = list_groups_hydrated(&hub).await.unwrap();
        assert!(
            groups.is_empty(),
            "empty group must be deleted on 0-member failure"
        );

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn prepare_without_stash_live_does_not_mutate_live_force_persist() {
        let (hub, dir) = test_hub("unstashed-force-persist");
        let s = make_session("ses_live", 1);
        hub.insert_session(s.clone());
        assert!(!s.lock().force_persist);

        create_group(&hub, Some("G".into()), vec!["ses_live".into()], false)
            .await
            .unwrap();

        assert!(
            !s.lock().force_persist,
            "live session must not retain force_persist = true when stash_live is false"
        );
        hub.store.flush().unwrap();
        let persisted = hub.store.load("ses_live").unwrap();
        assert_eq!(persisted.info.id, "ses_live");

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn text_only_active_and_queued_stash_succeeds_without_attachment_depot() {
        let name = format!("ref-stash-nodepot-{}", crate::util::random_hex(8));
        let dir = crate::ops::tests::scratch_dir().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        // Occupy `attachments` with a regular file so attachments::open fails while SQLite works.
        std::fs::write(dir.join("attachments"), b"not a directory").unwrap();
        let mut opts = crate::HubOptions::new(dir.clone());
        opts.home = None;
        let hub = Hub::new(opts);
        assert!(hub.store.attachments().is_err());

        let s = make_session("ses_text_only", 1);
        let queued = user_message(MessageSource::Human, "queued text".into(), vec![]);
        {
            let mut st = s.lock();
            st.info.status = SessionStatus::Running;
            st.queue.push_back(queued.clone());
        }
        hub.insert_session(s.clone());

        let res = stash_all(&hub, Some("NoDepot".into())).await.unwrap();
        assert!(res["group"]["id"].as_str().is_some());
        assert!(hub.session("ses_text_only").is_none());

        let raw = hub
            .store
            .read_stashed_resume("ses_text_only")
            .unwrap()
            .unwrap();
        let resume: StashedResume = serde_json::from_str(&raw).unwrap();
        assert!(matches!(resume.kind, StashResumeKind::Continue));
        assert_eq!(resume.pending_queue.len(), 1);
        assert_eq!(resume.pending_queue[0].id, queued.id);

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stash_close_failure_restores_queue_before_new_items() {
        let (hub, dir) = test_hub("close-fail-queue");
        let s = make_session("ses_fail_close", 1);
        let q1 = user_message(MessageSource::Human, "first".into(), vec![]);
        let q2 = user_message(MessageSource::Human, "second".into(), vec![]);
        {
            let mut st = s.lock();
            st.queue.push_back(q1.clone());
            st.queue.push_back(q2.clone());
        }
        hub.insert_session(s.clone());

        // Hold delete lease on this sid so close_in_batch fails cleanly.
        let lease = hub.begin_delete("ses_fail_close").unwrap();
        let edit = Arc::new(hub.update.session_edit().unwrap());
        let mut batch = hub.close_batch().await;
        let err = stash_live_session(&hub, &s, &edit, &mut batch)
            .await
            .unwrap_err();
        drop(batch);
        drop(lease);
        assert!(!err.message.is_empty());

        let st = s.lock();
        assert!(!st.closed);
        assert!(!st.force_persist);
        let ids: Vec<&str> = st.queue.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec![q1.id.as_str(), q2.id.as_str()]);
        drop(st);

        assert!(
            hub.store
                .read_stashed_resume("ses_fail_close")
                .unwrap()
                .is_none()
        );
        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_clear_failure_keeps_member_and_retry_does_not_duplicate_queue() {
        let (hub, dir) = test_hub("clear-fail-retry");
        let s = make_session("ses_retry_restore", 1);
        let queued = user_message(MessageSource::Human, "held item".into(), vec![]);
        s.lock().queue.push_back(queued.clone());
        hub.insert_session(s.clone());

        let res = stash_all(&hub, Some("Retry".into())).await.unwrap();
        let gid = res["group"]["id"].as_str().unwrap().to_string();
        assert!(hub.session("ses_retry_restore").is_none());

        // Block clearing stashed_resume to NULL while allowing reads.
        let conn = rusqlite::Connection::open(dir.join("ref.db")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_clear BEFORE UPDATE OF stashed_resume ON sessions
             WHEN NEW.stashed_resume IS NULL
             BEGIN SELECT RAISE(ABORT, 'clear_blocked'); END;",
        )
        .unwrap();

        let err = restore_group(&hub, gid.clone()).await.unwrap_err();
        assert!(err.message.contains("ses_retry_restore"), "{err:?}");
        // Session loaded, live queue NOT exposed until DB clear succeeds, stashed_resume intact.
        let live = hub.session("ses_retry_restore").unwrap();
        assert!(live.lock().queue.is_empty());
        assert!(live.lock().handoff_queue.is_none());
        assert!(
            hub.store
                .read_stashed_resume("ses_retry_restore")
                .unwrap()
                .is_some()
        );
        let groups = list_groups_hydrated(&hub).await.unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].members.len(), 1);

        // Remove failure trigger and retry: must succeed, clear stashed_resume, and NOT duplicate queue.
        conn.execute_batch("DROP TRIGGER block_clear;").unwrap();
        drop(conn);
        restore_group(&hub, gid).await.unwrap();
        assert_eq!(live.lock().queue.len(), 1);
        assert_eq!(live.lock().queue[0].id, queued.id);
        assert!(
            hub.store
                .read_stashed_resume("ses_retry_restore")
                .unwrap()
                .is_none()
        );
        assert!(list_groups_hydrated(&hub).await.unwrap().is_empty());

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn locked_group_retained_after_restore() {
        let (hub, dir) = test_hub("locked-restore");
        hub.insert_session(make_session("ses_lock_a", 1));
        let res = stash_all(&hub, Some("Locked".into())).await.unwrap();
        let gid = res["group"]["id"].as_str().unwrap().to_string();
        set_group_locked(&hub, gid.clone(), true).await.unwrap();

        restore_group(&hub, gid.clone()).await.unwrap();
        assert!(hub.session("ses_lock_a").is_some());
        let groups = list_groups_hydrated(&hub).await.unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].id, gid);
        assert!(groups[0].locked);
        assert_eq!(groups[0].members.len(), 1);

        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn running_stash_close_failure_preserves_persisted_queue() {
        let (hub, dir) = test_hub("running-stash-fail");
        let s = make_session("ses_run_fail", 1);
        let queued = user_message(MessageSource::Human, "queued prompt".into(), vec![]);
        s.lock().queue.push_back(queued.clone());
        hub.insert_session(s.clone());
        crate::ops::persist(&hub, &s);
        hub.store.flush().unwrap();

        // Start a run so abort triggers finish_run -> ops::persist during wait_idle.
        crate::engine::start_custom_run(&hub, &s, move |_, _, cancel| async move {
            cancel.cancelled().await;
        })
        .unwrap();

        // Block setting stashed_resume so the checked close fails after finish_run persists.
        let conn = rusqlite::Connection::open(dir.join("ref.db")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER block_stash BEFORE UPDATE OF stashed_resume ON sessions
             WHEN NEW.stashed_resume IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'stash_blocked'); END;",
        )
        .unwrap();
        drop(conn);

        let edit = Arc::new(hub.update.session_edit().unwrap());
        let mut batch = hub.close_batch().await;
        let err = stash_live_session(&hub, &s, &edit, &mut batch)
            .await
            .unwrap_err();
        drop(batch);
        assert!(err.message.contains("stash_blocked"), "{err:?}");

        let st = s.lock();
        assert!(!st.closed);
        assert!(st.handoff_queue.is_none());
        assert_eq!(st.queue.len(), 1);
        assert_eq!(st.queue[0].id, queued.id);
        drop(st);

        hub.store.flush().unwrap();
        let persisted = hub.store.load("ses_run_fail").unwrap();
        assert!(
            persisted.messages.iter().any(|m| m.id == queued.id),
            "persisted queue must survive failed stash after finish_run"
        );
        assert!(
            hub.store
                .read_stashed_resume("ses_run_fail")
                .unwrap()
                .is_none()
        );
        let _ = hub.store.close();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
