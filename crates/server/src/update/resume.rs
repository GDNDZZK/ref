//! Silent graceful session suspend/resume and post-update error handoff files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ref_proto::Message;
use serde::{Deserialize, Serialize};

use crate::hub::Hub;
use crate::util::write_atomic;

/// TTL for `update-resume.json` and `update-result.json` (10 minutes).
pub const RESUME_TTL_MS: i64 = 10 * 60 * 1000;
/// Allowed future clock skew when validating file timestamps (1 minute).
const MAX_FUTURE_SKEW_MS: i64 = 60 * 1000;

const RESUME_FILE: &str = "update-resume.json";
const RESULT_FILE: &str = "update-result.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuspendedSession {
    pub id: String,
    #[serde(default)]
    pub queue: Vec<Message>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResume {
    pub created_at_ms: i64,
    pub updated_from: String,
    pub updated_to: String,
    #[serde(default)]
    pub sessions: Vec<SuspendedSession>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResultFile {
    pub created_at_ms: i64,
    pub from_version: String,
    pub to_version: String,
    pub error: String,
}

pub fn resume_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RESUME_FILE)
}

pub fn result_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RESULT_FILE)
}

/// Captures all live sessions and their pending queues, clearing in-memory queues and marking
/// every live session for persistence so `ops::shutdown_all` saves them cleanly without
/// duplicating queued messages or restarting runs during shutdown.
pub fn suspend_live_sessions(
    hub: &Hub,
    state_dir: &Path,
    from_version: &str,
    to_version: &str,
) -> anyhow::Result<UpdateResume> {
    let mut sessions = Vec::new();
    for s in hub.sessions() {
        let mut st = s.lock();
        if st.closed {
            continue;
        }
        st.force_persist = true;
        let queue: Vec<Message> = st.queue.drain(..).collect();
        sessions.push(SuspendedSession {
            id: s.id.clone(),
            queue,
        });
    }
    let resume = UpdateResume {
        created_at_ms: ref_proto::now_ms(),
        updated_from: from_version.to_string(),
        updated_to: to_version.to_string(),
        sessions,
    };
    if let Err(e) = write_resume(state_dir, &resume) {
        restore_suspended_queues(hub, resume.sessions);
        return Err(e);
    }
    Ok(resume)
}

/// Restores previously drained queues back to the front of each live session's queue.
pub(crate) fn restore_suspended_queues(hub: &Hub, sessions: Vec<SuspendedSession>) {
    for entry in sessions {
        if !entry.queue.is_empty()
            && let Some(s) = hub.session(&entry.id)
        {
            let mut st = s.lock();
            for msg in entry.queue.into_iter().rev() {
                st.queue.push_front(msg);
            }
        }
    }
}

pub fn write_resume(state_dir: &Path, resume: &UpdateResume) -> anyhow::Result<()> {
    let data = serde_json::to_vec_pretty(resume)?;
    write_atomic(&resume_path(state_dir), &data, true)?;
    Ok(())
}

pub fn write_result(state_dir: &Path, result: &UpdateResultFile) -> anyhow::Result<()> {
    let data = serde_json::to_vec_pretty(result)?;
    write_atomic(&result_path(state_dir), &data, true)?;
    Ok(())
}

fn is_fresh(created_at_ms: i64, now_ms: i64) -> bool {
    if created_at_ms > now_ms.saturating_add(MAX_FUTURE_SKEW_MS) {
        return false;
    }
    now_ms.saturating_sub(created_at_ms) <= RESUME_TTL_MS
}

/// Reads and unconditionally removes `update-resume.json`; returns `Some` only if fresh.
pub fn consume_resume(state_dir: &Path) -> Option<UpdateResume> {
    consume_resume_at(state_dir, ref_proto::now_ms())
}

pub(crate) fn consume_resume_at(state_dir: &Path, now_ms: i64) -> Option<UpdateResume> {
    let path = resume_path(state_dir);
    let raw = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", path.display());
            let _ = std::fs::remove_file(&path);
            return None;
        }
    };
    let _ = std::fs::remove_file(&path);
    match serde_json::from_slice::<UpdateResume>(&raw) {
        Ok(r) if is_fresh(r.created_at_ms, now_ms) => Some(r),
        Ok(_) => {
            tracing::info!("ignoring expired {}", path.display());
            None
        }
        Err(e) => {
            tracing::warn!("ignoring corrupt {}: {e}", path.display());
            None
        }
    }
}

/// Reads and unconditionally removes `update-result.json`; returns `Some` only if fresh.
pub fn consume_result(state_dir: &Path) -> Option<UpdateResultFile> {
    consume_result_at(state_dir, ref_proto::now_ms())
}

pub(crate) fn consume_result_at(state_dir: &Path, now_ms: i64) -> Option<UpdateResultFile> {
    let path = result_path(state_dir);
    let raw = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("cannot read {}: {e}", path.display());
            let _ = std::fs::remove_file(&path);
            return None;
        }
    };
    let _ = std::fs::remove_file(&path);
    match serde_json::from_slice::<UpdateResultFile>(&raw) {
        Ok(r) if is_fresh(r.created_at_ms, now_ms) => Some(r),
        Ok(_) => {
            tracing::info!("ignoring expired {}", path.display());
            None
        }
        Err(e) => {
            tracing::warn!("ignoring corrupt {}: {e}", path.display());
            None
        }
    }
}

/// Returns `true` only when no post-update error occurred and the running version matches the
/// intended update target after stripping any leading `v`/`V`.
fn should_mark_just_updated(had_error: bool, current_version: &str, expected_target: &str) -> bool {
    if had_error {
        return false;
    }
    let current = crate::update::semver::normalize_version(current_version);
    let target = crate::update::semver::normalize_version(expected_target);
    !current.is_empty() && current == target
}

/// Called right after `ref_server::start` (non-mock): consumes `update-result.json` and
/// `update-resume.json`, restores live sessions + pending queues, and records update status.
pub async fn restore_after_update(hub: &Arc<Hub>) {
    let Some(state_dir) = hub.opts.state_dir.as_deref() else {
        return;
    };
    let update_err = consume_result(state_dir);
    let had_error = if let Some(res) = update_err {
        tracing::warn!(
            from = %res.from_version,
            to = %res.to_version,
            "previous update attempt failed and rolled back: {}",
            res.error
        );
        hub.update.set_post_update_error(res.error);
        true
    } else {
        false
    };

    let Some(resume) = consume_resume(state_dir) else {
        return;
    };

    let mut restored = 0usize;
    for entry in resume.sessions {
        match crate::ops::get_or_load(hub, &entry.id).await {
            Ok(session) => {
                let mut restored_queue = false;
                if !entry.queue.is_empty() {
                    let mut st = session.lock();
                    let existing_ids: HashSet<String> = st
                        .messages
                        .iter()
                        .chain(st.queue.iter())
                        .map(|m| m.id.clone())
                        .collect();
                    for msg in entry.queue {
                        if !existing_ids.contains(&msg.id) {
                            st.queue.push_back(msg);
                            restored_queue = true;
                        }
                    }
                    if restored_queue {
                        st.force_persist = true;
                    }
                }
                if restored_queue {
                    crate::ops::persist(hub, &session);
                }
                restored += 1;
            }
            Err(e) => {
                tracing::warn!(session = %entry.id, "cannot restore suspended session: {e}");
            }
        }
    }
    tracing::info!(
        restored,
        from = %resume.updated_from,
        to = %resume.updated_to,
        "restored live sessions after restart"
    );
    if should_mark_just_updated(had_error, ref_proto::APP_VERSION, &resume.updated_to) {
        hub.update.set_just_updated_from(Some(resume.updated_from));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_proto::{MessageSource, Part, Role};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ref-update-resume-{name}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resume_round_trip_is_one_shot_and_enforces_ttl() {
        let dir = temp_dir("roundtrip");
        let now = 1_760_000_000_000i64;
        let msg = Message {
            id: "msg_1".into(),
            role: Role::User,
            time: now,
            time_end: None,
            source: MessageSource::Human,
            parts: vec![Part::Text {
                text: "queued prompt".into(),
                time: now,
            }],
            model: None,
            agent: None,
            usage: None,
            error: None,
        };
        let resume = UpdateResume {
            created_at_ms: now,
            updated_from: "0.2.6".into(),
            updated_to: "0.2.7".into(),
            sessions: vec![SuspendedSession {
                id: "ses_abc".into(),
                queue: vec![msg],
            }],
        };
        write_resume(&dir, &resume).unwrap();
        assert!(resume_path(&dir).exists());

        // Consuming once returns the payload and deletes the file.
        let loaded = consume_resume_at(&dir, now + 5_000).unwrap();
        assert_eq!(loaded.updated_from, "0.2.6");
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].queue.len(), 1);
        assert!(!resume_path(&dir).exists());
        assert!(consume_resume_at(&dir, now + 5_000).is_none());

        // Expired resume file is deleted and ignored.
        write_resume(&dir, &resume).unwrap();
        assert!(consume_resume_at(&dir, now + RESUME_TTL_MS + 1).is_none());
        assert!(!resume_path(&dir).exists());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn result_file_round_trip_and_ttl() {
        let dir = temp_dir("result");
        let now = 1_760_000_000_000i64;
        let res = UpdateResultFile {
            created_at_ms: now,
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
            error: "file locked".into(),
        };
        write_result(&dir, &res).unwrap();
        let loaded = consume_result_at(&dir, now + 1000).unwrap();
        assert_eq!(loaded.error, "file locked");
        assert!(!result_path(&dir).exists());

        write_result(&dir, &res).unwrap();
        assert!(consume_result_at(&dir, now + RESUME_TTL_MS + 10).is_none());
        assert!(!result_path(&dir).exists());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn should_mark_just_updated_requires_matching_target_without_error() {
        // Upgrade match (with and without leading `v`/`V`).
        assert!(should_mark_just_updated(false, "0.2.7-rc.9", "0.2.7-rc.9"));
        assert!(should_mark_just_updated(false, "0.2.7-rc.9", "v0.2.7-rc.9"));
        assert!(should_mark_just_updated(false, "v0.2.7", "0.2.7"));
        assert!(should_mark_just_updated(false, "V0.2.7", "v0.2.7"));

        // Downgrade match (current version equals the older target version).
        assert!(should_mark_just_updated(false, "0.2.6", "v0.2.6"));
        assert!(should_mark_just_updated(false, "0.2.7-rc.7", "0.2.7-rc.7"));

        // Version unchanged / swap aborted before replacing binaries.
        assert!(!should_mark_just_updated(false, "0.2.7-rc.8", "0.2.7-rc.9"));
        assert!(!should_mark_just_updated(
            false,
            "0.2.7-rc.8",
            "v0.2.7-rc.9"
        ));

        // Post-update error suppresses `just_updated_from` even when versions match.
        assert!(!should_mark_just_updated(true, "0.2.7-rc.9", "0.2.7-rc.9"));
        assert!(!should_mark_just_updated(true, "0.2.7-rc.9", "v0.2.7-rc.9"));

        // Empty or prefix-only strings never match.
        assert!(!should_mark_just_updated(false, "", ""));
        assert!(!should_mark_just_updated(false, "   ", "   "));
        assert!(!should_mark_just_updated(false, "v", "v"));
        assert!(!should_mark_just_updated(false, "", "0.2.7-rc.9"));
        assert!(!should_mark_just_updated(false, "0.2.7-rc.9", ""));
    }
}
