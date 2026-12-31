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

async fn preflight(hub: &Hub, sid: &str) -> Result<(), ApiError> {
    let store = hub.store.clone();
    let sid = sid.to_owned();
    tokio::task::spawn_blocking(move || store.check_stash(&sid))
        .await
        .map_err(|_| ApiError::from(RETRY))?
        .map_err(ApiError::from)
}

async fn stash_live_session<'a>(
    hub: &'a Arc<Hub>,
    s: &Arc<Session>,
    edit: &Arc<SessionEdit>,
    batch: &mut CloseBatch<'a>,
) -> Result<(), ApiError> {
    preflight(hub, &s.id).await?;
    let (kind, pending_queue) = {
        let mut st = s.lock();
        let active = st.run.is_some()
            || !st.queue.is_empty()
            || !matches!(st.info.status, SessionStatus::Idle);
        if st.text_base.conflicted()
            || st.closed
            || hub.shutdown.is_cancelled()
            || !hub.session(&s.id).is_some_and(|live| Arc::ptr_eq(&live, s))
            || (hub.store.needs_text_check() && active)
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
        let pending_queue: Vec<Message> = st.queue.drain(..).collect();
        if !pending_queue.is_empty() {
            crate::engine::emit_queue(hub, s, &st);
        }
        st.force_persist = true;
        (kind, pending_queue)
    };

    let resume_json = if matches!(kind, StashResumeKind::None) && pending_queue.is_empty() {
        None
    } else {
        let payload = StashedResume {
            kind,
            pending_queue,
        };
        Some(serde_json::to_string(&payload).map_err(|e| ApiError::from(e.to_string()))?)
    };

    if let Err(error) = crate::ops::close_in_batch(hub, s, edit, Some(batch)).await {
        if let Some(raw) = resume_json.as_ref() {
            let payload: StashedResume =
                serde_json::from_str(raw).map_err(|_| ApiError::from(RETRY))?;
            let mut st = s.lock();
            if !st.closed && hub.session(&s.id).is_some_and(|live| Arc::ptr_eq(&live, s)) {
                for m in payload.pending_queue.into_iter().rev() {
                    st.queue.push_front(m);
                }
                crate::engine::emit_queue(hub, s, &st);
                if !crate::ops::persist_locked(hub, s, &st, true) {
                    tracing::warn!("stash recovery snapshot refused");
                }
            }
        }
        return Err(ApiError::from(error));
    }

    let store = hub.store.clone();
    let sid = s.id.clone();
    in_edit(edit, move || store.set_stashed_resume(&sid, resume_json))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;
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
    if let Some(s) = hub.session(session_id) {
        if let Some(batch) = batch {
            stash_live_session(hub, &s, edit, batch).await?;
        } else {
            let base = {
                let st = s.lock();
                if !crate::ops::persist_locked(hub, &s, &st, true) {
                    return Err(ApiError::from(RETRY));
                }
                st.text_base.clone()
            };
            if hub.store.needs_text_check() {
                let store = hub.store.clone();
                in_edit(edit, move || store.check_text_save(base))
                    .await
                    .map_err(|_| ApiError::from(RETRY))?
                    .map_err(ApiError::from)?;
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
    edit: &Arc<SessionEdit>,
) -> Result<bool, ApiError> {
    preflight(hub, session_id).await?;
    if let Some(live) = hub.session(session_id) {
        if live.lock().text_base.conflicted() {
            return Err(ApiError::from(RETRY));
        }
        return Ok(false);
    }
    let s = crate::ops::get_or_load(hub, session_id)
        .await
        .map_err(ApiError::from)?;

    let store = hub.store.clone();
    let sid = session_id.to_string();
    let raw_resume = in_edit(edit, move || store.take_stashed_resume(&sid))
        .await
        .map_err(|e| ApiError::from(e.to_string()))?
        .map_err(ApiError::from)?;

    let Some(raw) = raw_resume else {
        return Ok(true);
    };
    let resume = match serde_json::from_str::<StashedResume>(&raw) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(session = %session_id, "ignoring corrupt stashed_resume: {e}");
            return Ok(true);
        }
    };
    if !resume.pending_queue.is_empty() {
        let mut st = s.lock();
        if st.closed
            || st.text_base.conflicted()
            || !hub
                .session(&s.id)
                .is_some_and(|live| Arc::ptr_eq(&live, &s))
        {
            return Err(ApiError::from(RETRY));
        }
        st.queue.extend(resume.pending_queue);
        crate::engine::emit_queue(hub, &s, &st);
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
            if let Err(e) = in_edit(&edit, move || store.add_to_group(gid, sid, None))
                .await
                .map_err(|e| ApiError::from(e.to_string()))
                .and_then(|r| r.map_err(ApiError::from))
            {
                tracing::warn!("group membership failed; retaining stashed queue");
                return Err(e);
            }
            Ok(())
        }
        .await;
        match step {
            Ok(()) => added += 1,
            Err(e) => {
                drop(batch);
                if added == 0 {
                    let store = hub.store.clone();
                    let gid = group_id.clone();
                    if !matches!(
                        in_edit(&edit, move || store.delete_group(gid)).await,
                        Ok(Ok(_))
                    ) {
                        tracing::warn!("empty stash group cleanup failed");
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
    prepare_group_members(hub, std::slice::from_ref(&session_id), stash_live, &edit).await?;
    let store = hub.store.clone();
    let raw = in_edit(&edit, move || {
        store.add_to_group(group_id, session_id, position)
    })
    .await
    .map_err(|e| ApiError::from(e.to_string()))?
    .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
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
    let mut partial = false;
    for m in &group.members {
        let Ok(restored) = restore_session(hub, &m.session_id, &edit).await else {
            partial = true;
            continue;
        };
        consumed.insert(m.session_id.clone());
        if restored {
            restored_ids.push(m.session_id.clone());
        }
    }

    let store = hub.store.clone();
    let raw = in_edit(&edit, move || {
        store.finish_restore_group(group_id, consumed)
    })
    .await
    .map_err(|e| ApiError::from(e.to_string()))?
    .map_err(ApiError::from)?;
    let groups = hydrate_groups(hub, raw);
    hub.broadcast_groups_changed(groups.clone());
    if partial {
        return Err(ApiError::from(RETRY));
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

    let restored = restore_session(hub, &session_id, &edit).await?;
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
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!(
                "ref-stash-test-{tag}-{}",
                crate::util::random_hex(8)
            ));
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
        assert_eq!(err.message, RETRY);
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
        let json = store.take_stashed_resume(&s.id).unwrap().unwrap();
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
}
