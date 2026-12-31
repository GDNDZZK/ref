//! Session persistence in SQLite (`<data_dir>/ref.db`).
//!
//! All database access happens on one dedicated thread that owns the connection; callers
//! talk to it through an mpsc queue. Saves are fire-and-forget (and coalesced per session),
//! reads block the caller until the reply arrives (use `spawn_blocking` from async code).
//! Because every operation goes through the same FIFO queue, a read always observes the
//! writes queued before it.
//!
//! Saves are incremental: the thread keeps, per session, a hash of every persisted message
//! (by position) and of the info row; only changed rows are written and rows beyond the
//! current length are deleted (undo). One save = one transaction.
//!
//! Legacy JSON files (`<data_dir>/sessions/<id>.json`) are imported once on startup; the
//! directory is then renamed to `sessions.imported`.

use crate::agent_switch::Rewrite;
use crate::attachments::{self, Depot};
use crate::update::resume::Claimed;
use ref_proto::{Message, SessionInfo, compute_layout_meta};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const SCHEMA_VERSION: i64 = 6;

/// Database file name inside the data directory.
const DB_FILE: &str = "ref.db";

/// Longest accepted session id.
const MAX_ID_LEN: usize = 128;

/// How long SQLite waits for a lock held by another connection.
const DB_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// SQLite's `LIMIT -1`: no limit.
const NO_LIMIT: i64 = -1;

/// Minimum character count required for FTS5 trigram queries.
const FTS_TRIGRAM_MIN_CHARS: usize = 3;

const STORE_UNAVAILABLE: &str = "session store is not available";

/// Full persisted state of one session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Persisted {
    pub info: SessionInfo,
    pub messages: Vec<Message>,
    /// must_report bookkeeping.
    #[serde(default)]
    pub reported: bool,
    /// The recommend-compaction notice was already injected in the current context epoch.
    #[serde(default)]
    pub context_notice: bool,
    /// Whether the session's model was explicitly chosen rather than inherited from defaults.
    #[serde(default)]
    pub model_explicit: bool,
    /// 0-based sequence index of `messages[0]`.
    #[serde(default)]
    pub window_start_seq: u64,
    /// Persist the session row even when `messages` is empty.
    #[serde(default)]
    pub force_persist: bool,
}

/// Raw persisted stash group row + ordered member `(session_id, position, info)`.
#[derive(Debug, Clone)]
pub(crate) struct RawGroup {
    pub id: String,
    pub name: String,
    pub locked: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub members: Vec<(String, u32, SessionInfo)>,
}

/// Session state besides info/messages, stored as JSON in `sessions.extra`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Extra {
    #[serde(default)]
    reported: bool,
    #[serde(default)]
    context_notice: bool,
    #[serde(default)]
    model_explicit: bool,
}

/// Error of a database operation; it reaches callers as its message.
#[derive(Debug)]
struct StoreError(String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError(e.to_string())
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        StoreError(e.to_string())
    }
}

impl From<String> for StoreError {
    fn from(e: String) -> Self {
        StoreError(e)
    }
}

type DbResult<T> = Result<T, StoreError>;

type Reply<T> = mpsc::Sender<Result<T, String>>;

#[derive(Debug, Default)]
pub(crate) struct SessionQuery {
    pub cwd: Option<String>,
    pub creator: Option<String>,
    pub extra_creator_ids: Vec<String>,
    pub query: Option<String>,
    pub exclude_ids: Vec<String>,
}

enum Cmd {
    Save(Box<Persisted>),
    Load(String, Reply<Persisted>),
    SaveLive(Box<Persisted>, Arc<TextBase>, Vec<Rewrite>),
    SaveChecked(
        Box<Persisted>,
        Arc<TextBase>,
        Vec<Rewrite>,
        Reply<SaveResult>,
    ),
    CheckTextSave(Arc<TextBase>, Reply<()>),
    CheckDelete(String, Reply<()>),
    CheckStash(String, Reply<()>),
    ReferenceLease(Reply<bool>),
    LoadForLive(String, Reply<LiveLoad>),
    LoadMessagesRangeStrict(String, u64, u64, Reply<StrictRange>),
    LoadDisplayRange(String, u64, u64, u64, Reply<Vec<Message>>),
    LoadMessage(String, String, Option<u64>, Reply<Option<(u64, Message)>>),
    LoadMessagesRange(String, u64, u64, Reply<Vec<Message>>),
    LoadMessagesBefore {
        session_id: String,
        before_seq: u64,
        limit: usize,
        max_bytes: usize,
        reply: Reply<(Vec<Message>, u64, u64)>,
        window: u64,
    },
    MessageSeq(String, String, Option<u64>, Reply<Option<u64>>),
    CheckPrefix(String, u64, Vec<String>, Reply<()>),
    LastHumanSeqBefore(String, u64, Reply<Option<u64>>),
    CompactionSeqBefore(String, u64, Reply<u64>),
    Exists(String, Reply<bool>),
    ResolveId(String, Reply<String>),
    IdsByName(String, Reply<Vec<String>>),
    ResolveSessions {
        queries: Vec<String>,
        exclude_live_ids: HashSet<String>,
        reply: Reply<HashMap<String, Option<String>>>,
    },
    CountExcluding {
        creator: Option<String>,
        creator_ids: Vec<String>,
        exclude_ids: Vec<String>,
        reply: Reply<usize>,
    },
    PageExcluding {
        creator: Option<String>,
        creator_ids: Vec<String>,
        exclude_ids: Vec<String>,
        limit: usize,
        offset: usize,
        reply: Reply<Vec<SessionInfo>>,
    },
    PageForExcluding {
        filter: SessionQuery,
        limit: usize,
        offset: usize,
        reply: Reply<(Vec<SessionInfo>, usize)>,
    },
    TotalExcluding {
        exclude_ids: Vec<String>,
        reply: Reply<usize>,
    },
    List {
        cwd: Option<String>,
        creator: Option<String>,
        extra_creator_ids: Vec<String>,
        query: Option<String>,
        limit: Option<usize>,
        exclude_ids: Vec<String>,
        reply: Reply<Vec<SessionInfo>>,
    },
    Infos(Vec<String>, Reply<Vec<SessionInfo>>),
    DeleteSession(String, Reply<bool>),
    SetPinned(String, Option<i64>, Reply<Option<SessionInfo>>),
    SetStashedResume(String, Option<String>, Reply<()>),
    TakeStashedResume(String, Reply<Option<String>>),
    ListGroups(Reply<Vec<RawGroup>>),
    CreateGroup {
        id: String,
        name: String,
        session_ids: Vec<String>,
        reply: Reply<Vec<RawGroup>>,
    },
    RenameGroup {
        group_id: String,
        name: String,
        reply: Reply<Vec<RawGroup>>,
    },
    SetGroupLocked {
        group_id: String,
        locked: bool,
        reply: Reply<Vec<RawGroup>>,
    },
    DeleteGroup {
        group_id: String,
        reply: Reply<Vec<RawGroup>>,
    },
    AddToGroup {
        group_id: String,
        session_id: String,
        position: Option<u32>,
        reply: Reply<Vec<RawGroup>>,
    },
    MoveGroupMember {
        from_group_id: Option<String>,
        to_group_id: String,
        session_id: String,
        position: u32,
        reply: Reply<Vec<RawGroup>>,
    },
    RemoveFromGroup {
        group_id: String,
        session_id: String,
        reply: Reply<Vec<RawGroup>>,
    },
    MergeGroups {
        source_group_id: String,
        target_group_id: String,
        reply: Reply<Vec<RawGroup>>,
    },
    FinishRestoreGroup {
        group_id: String,
        consumed: HashSet<String>,
        reply: Reply<Vec<RawGroup>>,
    },
    Attachments(Reply<Arc<Depot>>),
    RetireHandoff(Box<Claimed>, Reply<()>),
    Flush(Reply<()>),
    Close(Reply<()>),
}

#[derive(Debug, Clone)]
pub struct Store {
    pub path: PathBuf,
    tx: mpsc::Sender<Cmd>,
    needs_check: Arc<AtomicBool>,
}
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub(crate) fn normalize_filter(value: Option<String>) -> Option<String> {
    value.and_then(|v| {
        let trimmed = v.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}
impl Store {
    /// Opens (or creates) `<data_dir>/ref.db` on a background thread.
    pub fn new(data_dir: PathBuf) -> Store {
        let data_dir = std::path::absolute(&data_dir).unwrap_or(data_dir);
        let path = data_dir.join(DB_FILE);
        let (tx, rx) = mpsc::channel();
        let p2 = path.clone();
        let needs_check = Arc::new(AtomicBool::new(true));
        let flag = needs_check.clone();
        std::thread::Builder::new()
            .name("ref-store".into())
            .spawn(move || db_thread(&data_dir, &p2, rx, flag))
            .expect("spawning the store thread");
        Store {
            path,
            tx,
            needs_check,
        }
    }

    fn call<T>(&self, f: impl FnOnce(Reply<T>) -> Cmd) -> Result<T, String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(f(tx))
            .map_err(|_| STORE_UNAVAILABLE.to_string())?;
        rx.recv().map_err(|_| STORE_UNAVAILABLE.to_string())?
    }

    /// Blocking checkout. The returned Arc keeps the shared lease alive
    /// even if a concurrent Close drops the database thread's reference.
    pub(crate) fn attachments(&self) -> Result<Arc<Depot>, String> {
        self.call(Cmd::Attachments)
    }

    /// Queue an incremental save (non-blocking). Sessions without messages that were never
    /// saved are skipped.
    pub fn save(&self, p: Persisted) {
        if !valid_id(&p.info.id) {
            tracing::warn!("not persisting session with invalid id {:?}", p.info.id);
            return;
        }
        if self.tx.send(Cmd::Save(Box::new(p))).is_err() {
            tracing::warn!("session store is gone; save dropped");
        }
    }

    /// Commits what is queued, then closes the database file for good (later saves are
    /// dropped, reads fail). Windows cannot delete a directory with an open SQLite file in it.
    pub fn close(&self) -> Result<(), String> {
        self.call(Cmd::Close)
    }

    #[cfg(test)]
    pub(crate) fn w3_queue_close(&self) -> Result<mpsc::Receiver<Result<(), String>>, ()> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Cmd::Close(tx)).map_err(|_| ())?;
        Ok(rx)
    }

    /// Wait until every queued write is committed.
    pub fn flush(&self) -> Result<(), String> {
        self.call(Cmd::Flush)
    }

    /// Queue the FIFO barrier now; the shutdown waiter owns only its receiver.
    pub(crate) fn queue_flush(&self) -> Result<mpsc::Receiver<Result<(), String>>, String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Cmd::Flush(tx))
            .map_err(|_| STORE_UNAVAILABLE.to_string())?;
        #[cfg(test)]
        final_probe::hit(&self.path, "", final_probe::Point::FlushQueued);
        Ok(rx)
    }

    pub fn load(&self, id: &str) -> Result<Persisted, String> {
        if !valid_id(id) {
            return Err(format!("Invalid session id: {id}"));
        }
        self.call(|r| Cmd::Load(id.to_string(), r))
    }

    pub fn exists(&self, id: &str) -> bool {
        if !valid_id(id) {
            return false;
        }
        self.call(|r| Cmd::Exists(id.to_string(), r))
            .unwrap_or_else(|e| {
                tracing::error!("checking whether session {id} exists failed: {e}");
                false
            })
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        self.delete_session(id).map(|_| ())
    }

    pub(crate) fn delete_session(&self, id: &str) -> Result<bool, String> {
        if !valid_id(id) {
            return Err(format!("Invalid session id: {id}"));
        }
        self.call(|r| Cmd::DeleteSession(id.to_string(), r))
    }

    pub(crate) fn retire_handoff(&self, claim: Claimed) -> Result<(), String> {
        self.call(|r| Cmd::RetireHandoff(Box::new(claim), r))
    }

    pub(crate) fn reference_lease(&self) -> Result<bool, String> {
        self.call(Cmd::ReferenceLease)
    }

    pub(crate) fn needs_text_check(&self) -> bool {
        self.needs_check.load(Ordering::Acquire)
    }

    pub(crate) fn save_live(&self, p: Persisted, base: Arc<TextBase>) -> bool {
        if !base.bind(&p.info.id)
            || self
                .tx
                .send(Cmd::SaveLive(
                    Box::new(p),
                    base.clone(),
                    base.take_switches(),
                ))
                .is_err()
        {
            base.mark_conflict();
            tracing::warn!("session save unavailable");
            return false;
        }
        true
    }

    pub(crate) fn save_checked(
        &self,
        p: Persisted,
        base: Arc<TextBase>,
    ) -> Result<SaveWait, String> {
        #[cfg(test)]
        let sid = p.info.id.clone();
        let (reply, rx) = mpsc::channel();
        if !base.bind(&p.info.id)
            || self
                .tx
                .send(Cmd::SaveChecked(
                    Box::new(p),
                    base.clone(),
                    base.take_switches(),
                    reply,
                ))
                .is_err()
        {
            base.mark_conflict();
            return Err(conflict().0);
        }
        #[cfg(test)]
        final_probe::hit(&self.path, &sid, final_probe::Point::CheckedQueued);
        Ok(SaveWait { base, rx })
    }

    pub(crate) fn check_text_save(&self, base: Arc<TextBase>) -> Result<(), String> {
        let result = self.call(|r| Cmd::CheckTextSave(base.clone(), r));
        if result.is_err() {
            base.mark_conflict();
        }
        result
    }

    pub(crate) fn check_stash(&self, id: &str) -> Result<(), String> {
        if !valid_id(id) {
            return Err("Invalid session id".into());
        }
        self.call(|r| Cmd::CheckStash(id.into(), r))
    }

    pub(crate) fn check_delete(&self, id: &str) -> Result<(), String> {
        if !valid_id(id) {
            return Err(STORE_UNAVAILABLE.into());
        }
        self.call(|r| Cmd::CheckDelete(id.into(), r))
    }

    pub(crate) fn load_for_live(&self, id: &str) -> Result<LiveLoad, String> {
        if !valid_id(id) {
            return Err(STORE_UNAVAILABLE.into());
        }
        self.call(|r| Cmd::LoadForLive(id.into(), r))
    }

    #[cfg(test)]
    fn load_active_window(&self, id: &str) -> Result<Persisted, String> {
        self.load_for_live(id).map(|loaded| loaded.p)
    }

    pub(crate) fn load_messages_range_strict(
        &self,
        sid: &str,
        start: u64,
        end: u64,
    ) -> Result<StrictRange, String> {
        self.call(|r| Cmd::LoadMessagesRangeStrict(sid.into(), start, end, r))
    }

    pub(crate) fn load_display_range(
        &self,
        sid: &str,
        start: u64,
        end: u64,
        window: u64,
    ) -> Result<Vec<Message>, String> {
        self.call(|r| Cmd::LoadDisplayRange(sid.into(), start, end, window, r))
    }

    #[cfg(test)]
    pub(crate) fn load_message(
        &self,
        session_id: &str,
        message_id: &str,
    ) -> Result<Option<Message>, String> {
        self.load_bound(session_id, message_id, None)
            .map(|row| row.map(|(_, m)| m))
    }

    pub(crate) fn load_bound(
        &self,
        sid: &str,
        mid: &str,
        upper: Option<u64>,
    ) -> Result<Option<(u64, Message)>, String> {
        if !valid_id(sid) || !valid_id(mid) {
            return Err(conflict().0);
        }
        self.call(|r| Cmd::LoadMessage(sid.into(), mid.into(), upper, r))
    }

    pub(crate) fn check_prefix(
        &self,
        sid: &str,
        window: u64,
        ids: Vec<String>,
    ) -> Result<(), String> {
        prefix_ids(sid, window, &ids).map_err(|_| conflict().0)?;
        if window == 0 || ids.is_empty() {
            return Ok(());
        }
        self.call(|r| Cmd::CheckPrefix(sid.into(), window, ids, r))
    }

    pub(crate) fn load_messages_range(
        &self,
        session_id: &str,
        start_seq: u64,
        end_seq: u64,
    ) -> Result<Vec<Message>, String> {
        if !valid_id(session_id) || start_seq >= end_seq {
            return Ok(Vec::new());
        }
        self.call(|r| Cmd::LoadMessagesRange(session_id.to_string(), start_seq, end_seq, r))
    }

    pub(crate) fn load_messages_before(
        &self,
        session_id: &str,
        before_seq: u64,
        limit: usize,
        max_bytes: usize,
        window: u64,
    ) -> Result<(Vec<Message>, u64, u64), String> {
        self.call(|reply| Cmd::LoadMessagesBefore {
            session_id: session_id.to_string(),
            before_seq,
            limit,
            window,
            max_bytes,
            reply,
        })
    }

    pub(crate) fn message_seq(
        &self,
        session_id: &str,
        message_id: &str,
        upper: Option<u64>,
    ) -> Result<Option<u64>, String> {
        if !valid_id(session_id) || !valid_id(message_id) {
            return Err(conflict().0);
        }
        self.call(|r| Cmd::MessageSeq(session_id.into(), message_id.into(), upper, r))
    }

    pub(crate) fn last_human_seq_before(
        &self,
        session_id: &str,
        before_seq: u64,
    ) -> Result<Option<u64>, String> {
        if !valid_id(session_id) || before_seq == 0 {
            return Ok(None);
        }
        self.call(|r| Cmd::LastHumanSeqBefore(session_id.to_string(), before_seq, r))
    }

    pub(crate) fn compaction_seq_before(
        &self,
        session_id: &str,
        before_seq: u64,
    ) -> Result<u64, String> {
        if !valid_id(session_id) || before_seq == 0 {
            return Ok(0);
        }
        self.call(|r| Cmd::CompactionSeqBefore(session_id.to_string(), before_seq, r))
    }

    pub(crate) fn resolve_id(&self, q: &str) -> Result<String, String> {
        self.call(|r| Cmd::ResolveId(q.trim().to_string(), r))
    }

    pub(crate) fn ids_by_name(&self, name: &str) -> Vec<String> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Vec::new();
        }
        self.call(|r| Cmd::IdsByName(name, r)).unwrap_or_else(|e| {
            tracing::warn!("resolving session ids by name failed: {e}");
            Vec::new()
        })
    }

    pub(crate) fn resolve_sessions(
        &self,
        queries: &[String],
        exclude_live_ids: HashSet<String>,
    ) -> Result<HashMap<String, Option<String>>, String> {
        if queries.is_empty() {
            return Ok(HashMap::new());
        }
        let queries = queries.to_vec();
        self.call(|reply| Cmd::ResolveSessions {
            queries,
            exclude_live_ids,
            reply,
        })
    }

    pub(crate) fn count_excluding(
        &self,
        creator: Option<String>,
        creator_ids: Vec<String>,
        exclude_ids: Vec<String>,
    ) -> usize {
        let creator = normalize_filter(creator);
        self.call(|reply| Cmd::CountExcluding {
            creator,
            creator_ids,
            exclude_ids,
            reply,
        })
        .unwrap_or_else(|e| {
            tracing::warn!("counting history sessions failed: {e}");
            0
        })
    }

    pub(crate) fn page_excluding(
        &self,
        creator: Option<String>,
        creator_ids: Vec<String>,
        exclude_ids: Vec<String>,
        limit: usize,
        offset: usize,
    ) -> Vec<SessionInfo> {
        if limit == 0 {
            return Vec::new();
        }
        let creator = normalize_filter(creator);
        self.call(|reply| Cmd::PageExcluding {
            creator,
            creator_ids,
            exclude_ids,
            limit,
            offset,
            reply,
        })
        .unwrap_or_else(|e| {
            tracing::warn!("paging history sessions failed: {e}");
            Vec::new()
        })
    }

    pub(crate) fn page_for_excluding(
        &self,
        filter: SessionQuery,
        limit: usize,
        offset: usize,
    ) -> (Vec<SessionInfo>, usize) {
        let filter = SessionQuery {
            cwd: normalize_filter(filter.cwd),
            creator: normalize_filter(filter.creator),
            extra_creator_ids: filter.extra_creator_ids,
            query: normalize_filter(filter.query),
            exclude_ids: filter.exclude_ids,
        };
        self.call(|reply| Cmd::PageForExcluding {
            filter,
            limit,
            offset,
            reply,
        })
        .unwrap_or_else(|e| {
            tracing::warn!("paging history sessions failed: {e}");
            (Vec::new(), 0)
        })
    }

    pub(crate) fn total_history_sessions(&self, exclude_ids: &[String]) -> Option<usize> {
        let exclude_ids = exclude_ids.to_vec();
        match self.call(|reply| Cmd::TotalExcluding { exclude_ids, reply }) {
            Ok(total) => Some(total),
            Err(e) => {
                tracing::warn!("counting history total failed: {e}");
                None
            }
        }
    }

    /// All persisted session infos, pinned first (`pinned_at` desc) then newest `COALESCE(closed_at, updated_at)` first.
    pub fn list(&self) -> Vec<SessionInfo> {
        self.list_for(None, None, None, None)
    }

    /// Persisted session infos matching optional `cwd`, `creator`, and `query`, pinned first
    /// (`pinned_at` desc) then newest `COALESCE(closed_at, updated_at)` first, at most `limit`.
    pub(crate) fn list_for(
        &self,
        cwd: Option<String>,
        creator: Option<String>,
        query: Option<String>,
        limit: Option<usize>,
    ) -> Vec<SessionInfo> {
        self.list_for_excluding(cwd, creator, Vec::new(), query, limit, Vec::new())
    }

    pub(crate) fn list_for_excluding(
        &self,
        cwd: Option<String>,
        creator: Option<String>,
        extra_creator_ids: Vec<String>,
        query: Option<String>,
        limit: Option<usize>,
        exclude_ids: Vec<String>,
    ) -> Vec<SessionInfo> {
        let cwd = normalize_filter(cwd);
        let creator = normalize_filter(creator);
        let query = normalize_filter(query);
        self.call(|reply| Cmd::List {
            cwd,
            creator,
            extra_creator_ids,
            query,
            limit,
            exclude_ids,
            reply,
        })
        .unwrap_or_else(|e| {
            tracing::warn!("listing sessions failed: {e}");
            Vec::new()
        })
    }

    /// Persisted `SessionInfo` rows for the given valid session ids (skips missing/corrupt rows).
    /// Fails when they cannot be read, e.g. because the store is closed.
    pub(crate) fn infos(&self, ids: Vec<String>) -> Result<Vec<SessionInfo>, String> {
        let ids: Vec<String> = ids.into_iter().filter(|id| valid_id(id)).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.call(|r| Cmd::Infos(ids, r))
    }

    pub fn set_pinned(
        &self,
        id: &str,
        pinned_at: Option<i64>,
    ) -> Result<Option<SessionInfo>, String> {
        if !valid_id(id) {
            return Ok(None);
        }
        self.call(|r| Cmd::SetPinned(id.to_string(), pinned_at, r))
    }

    pub(crate) fn set_stashed_resume(
        &self,
        id: &str,
        resume: Option<String>,
    ) -> Result<(), String> {
        if !valid_id(id) {
            return Err(format!("Invalid session id: {id}"));
        }
        self.call(|r| Cmd::SetStashedResume(id.to_string(), resume, r))
    }

    pub(crate) fn take_stashed_resume(&self, id: &str) -> Result<Option<String>, String> {
        if !valid_id(id) {
            return Ok(None);
        }
        self.call(|r| Cmd::TakeStashedResume(id.to_string(), r))
    }

    pub(crate) fn list_groups_raw(&self) -> Result<Vec<RawGroup>, String> {
        self.call(Cmd::ListGroups)
    }

    pub(crate) fn create_group(
        &self,
        id: String,
        name: String,
        session_ids: Vec<String>,
    ) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::CreateGroup {
            id,
            name,
            session_ids,
            reply,
        })
    }

    pub(crate) fn rename_group(
        &self,
        group_id: String,
        name: String,
    ) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::RenameGroup {
            group_id,
            name,
            reply,
        })
    }

    pub(crate) fn set_group_locked(
        &self,
        group_id: String,
        locked: bool,
    ) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::SetGroupLocked {
            group_id,
            locked,
            reply,
        })
    }

    pub(crate) fn delete_group(&self, group_id: String) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::DeleteGroup { group_id, reply })
    }

    pub(crate) fn add_to_group(
        &self,
        group_id: String,
        session_id: String,
        position: Option<u32>,
    ) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::AddToGroup {
            group_id,
            session_id,
            position,
            reply,
        })
    }

    pub(crate) fn move_group_member(
        &self,
        from_group_id: Option<String>,
        to_group_id: String,
        session_id: String,
        position: u32,
    ) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::MoveGroupMember {
            from_group_id,
            to_group_id,
            session_id,
            position,
            reply,
        })
    }

    pub(crate) fn remove_from_group(
        &self,
        group_id: String,
        session_id: String,
    ) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::RemoveFromGroup {
            group_id,
            session_id,
            reply,
        })
    }

    pub(crate) fn merge_groups(
        &self,
        source_group_id: String,
        target_group_id: String,
    ) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::MergeGroups {
            source_group_id,
            target_group_id,
            reply,
        })
    }

    pub(crate) fn finish_restore_group(
        &self,
        group_id: String,
        consumed: HashSet<String>,
    ) -> Result<Vec<RawGroup>, String> {
        self.call(|reply| Cmd::FinishRestoreGroup {
            group_id,
            consumed,
            reply,
        })
    }

    pub(crate) fn finish_restore_group_member(
        &self,
        group_id: String,
        session_id: String,
    ) -> Result<Vec<RawGroup>, String> {
        self.finish_restore_group(group_id, HashSet::from([session_id]))
    }
}

// ---------------------------------------------------------------------------
// Database thread
// ---------------------------------------------------------------------------

pub(crate) struct StrictRange {
    pub(crate) writable_start: u64,
    pub(crate) messages: Vec<Message>,
    pub(crate) seal: [u8; 32],
    pub(crate) first_summary: Option<bool>,
    pub(crate) dup_anchor: Option<Message>,
}

pub(crate) struct LiveLoad {
    pub(crate) p: Persisted,
    pub(crate) base: Arc<TextBase>,
    pub(crate) dup_anchor: Option<Message>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaveResult {
    Committed,
    SkippedEmpty,
}

pub(crate) struct SaveWait {
    base: Arc<TextBase>,
    rx: mpsc::Receiver<Result<SaveResult, String>>,
}

impl SaveWait {
    pub(crate) fn wait(self, limit: Duration) -> Result<SaveResult, String> {
        match self.rx.recv_timeout(limit) {
            Ok(Ok(done)) if !self.base.conflicted() => Ok(done),
            _ => {
                self.base.mark_conflict();
                Err(conflict().0)
            }
        }
    }
}

struct LastSave {
    sid: String,
    result: SaveResult,
    shared_parent: Option<[u8; 32]>,
}

#[derive(PartialEq, Eq)]
struct SharedStamp {
    sid: String,
    end: u64,
    id_floor: u64,
    seal: [u8; 32],
}

// Immutable for this live generation. Even an out-of-band deletion cannot
// turn a previously ambiguous ID into a usable binding in this session.
#[derive(Default)]
struct FrozenIds {
    end: u64,
    repeated: HashSet<String>,
}

#[cfg(test)]
struct CloseProof {
    sid: String,
    text_only: bool,
    mid: String,
    counts: [std::sync::atomic::AtomicUsize; 4],
}

pub(crate) struct TextBase {
    floor: u64,
    frozen_ids: FrozenIds,
    state: Mutex<TextState>,
    // Session-side only: transfer edits to the next snapshot under the session lock.
    switches: Mutex<Vec<Rewrite>>,
    sid: std::sync::OnceLock<String>,
    last: Mutex<Option<LastSave>>,
    failed: AtomicBool,
    notice: tokio::sync::watch::Sender<bool>,
    #[cfg(test)]
    w3_close: std::sync::OnceLock<CloseProof>,
}

enum TextState {
    Fresh,
    Loaded(TextStamp),
    Shared { window: u64, stamp: SharedStamp },
    Conflict,
}

#[derive(PartialEq, Eq)]
struct TextStamp {
    sid: String,
    store: String,
    end: u64,
    id_floor: u64,
    seal: [u8; 32],
}

impl TextBase {
    fn new(floor: u64, state: TextState, frozen_ids: FrozenIds) -> Arc<Self> {
        let sid = std::sync::OnceLock::new();
        match &state {
            TextState::Loaded(old) => {
                let _ = sid.set(old.sid.clone());
            }
            TextState::Shared { stamp, .. } => {
                let _ = sid.set(stamp.sid.clone());
            }
            _ => {}
        }
        Arc::new(Self {
            floor,
            frozen_ids,
            state: Mutex::new(state),
            failed: AtomicBool::new(false),
            switches: Mutex::new(Vec::new()),
            sid,
            last: Mutex::new(None),
            notice: tokio::sync::watch::channel(false).0,
            #[cfg(test)]
            w3_close: std::sync::OnceLock::new(),
        })
    }

    pub(crate) fn record_switch(&self, edit: Rewrite) {
        crate::util::lock(&self.switches).push(edit);
    }

    fn take_switches(&self) -> Vec<Rewrite> {
        std::mem::take(&mut *crate::util::lock(&self.switches))
    }

    // Never wait on the DB thread's state mutex from a session lock.
    fn bind(&self, sid: &str) -> bool {
        valid_id(sid) && !self.conflicted() && self.sid.get_or_init(|| sid.to_owned()) == sid
    }

    pub(crate) fn fresh() -> Arc<Self> {
        Self::new(0, TextState::Fresh, FrozenIds::default())
    }

    pub(crate) fn id_floor(&self) -> u64 {
        self.frozen_ids.end
    }

    pub(crate) fn ambiguous(&self, mid: &str) -> bool {
        self.frozen_ids.repeated.contains(mid)
    }

    pub(crate) fn floor(&self) -> u64 {
        self.floor
    }

    pub(crate) fn mark_conflict(&self) {
        if !self.failed.swap(true, Ordering::AcqRel) {
            self.notice.send_replace(true);
        }
    }

    pub(crate) fn conflicted(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub(crate) fn wait_conflict(
        &self,
    ) -> std::pin::Pin<Box<dyn Future<Output = bool> + Send + 'static>> {
        let mut notice = self.notice.subscribe();
        Box::pin(async move { notice.wait_for(|failed| *failed).await.is_ok() })
    }
}

#[cfg(test)]
impl TextBase {
    pub(crate) fn arm_w3_close(&self, sid: &str, text_only: bool, mid: &str) -> bool {
        self.sid.get().is_some_and(|bound| bound == sid)
            && self
                .w3_close
                .set(CloseProof {
                    sid: sid.into(),
                    text_only,
                    mid: mid.into(),
                    counts: Default::default(),
                })
                .is_ok()
    }

    // Checked saves, target snapshots, exact refusal after transaction exit, draft restores.
    pub(crate) fn w3_close_counts(&self) -> [usize; 4] {
        let proof = self.w3_close.get().expect("close proof not armed");
        proof.counts.each_ref().map(|n| n.load(Ordering::SeqCst))
    }

    fn observe_w3_checked(
        &self,
        p: &Persisted,
        text_only: bool,
        result: &DbResult<SaveResult>,
        autocommit: bool,
    ) {
        let Some(proof) = self.w3_close.get() else {
            return;
        };
        proof.counts[0].fetch_add(1, Ordering::SeqCst);
        if p.info.id == proof.sid
            && text_only == proof.text_only
            && p.info.closed_at.is_some()
            && p.window_start_seq == 1
            && p.messages.len() == 2
            && p.messages[1].id == proof.mid
        {
            proof.counts[1].fetch_add(1, Ordering::SeqCst);
            if autocommit && matches!(result, Err(StoreError(s)) if s == "w3_close_insert_refused")
            {
                proof.counts[2].fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    pub(crate) fn w3_restored(&self) {
        if let Some(proof) = self.w3_close.get() {
            proof.counts[3].fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn conflict() -> StoreError {
    StoreError("Session history unavailable or changed; check before retrying.".into())
}

fn ensure(ok: bool) -> DbResult<()> {
    ok.then_some(()).ok_or_else(conflict)
}

/// A hint only. Never evidence of any physical row or permission to skip a write.
#[derive(PartialEq, Eq)]
struct Cached {
    info: u64,
    window_start_seq: u64,
    msgs: Vec<u64>,
}

/// `io::Write` adapter feeding a hasher (hashing serialized JSON without allocating).
struct HashWriter(std::hash::DefaultHasher);

impl std::io::Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_json<T: Serialize>(v: &T) -> u64 {
    let mut w = HashWriter(std::hash::DefaultHasher::new());
    // `HashWriter::write` never fails and the persisted types serialize infallibly.
    serde_json::to_writer(&mut w, v).expect("persisted types serialize");
    w.0.finish()
}

fn open(data_dir: &Path, path: &Path) -> DbResult<Connection> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(data_dir)
        .map_err(|e| format!("cannot create {}: {e}", data_dir.display()))?;
    let conn =
        Connection::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot restrict permissions of {}: {e}", path.display()))?;
    }
    conn.busy_timeout(DB_BUSY_TIMEOUT)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    migrate(&conn)?;
    Ok(conn)
}

fn migrate(conn: &Connection) -> DbResult<()> {
    let v: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if v > SCHEMA_VERSION {
        return Err(format!(
            "database schema version {v} is newer than supported ({SCHEMA_VERSION})"
        )
        .into());
    }
    if v < 1 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE IF NOT EXISTS sessions (
                 id TEXT PRIMARY KEY,
                 info TEXT NOT NULL,
                 cwd TEXT,
                 title TEXT,
                 name TEXT,
                 created_at INTEGER,
                 updated_at INTEGER,
                 extra TEXT
             );
             CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at);
             CREATE INDEX IF NOT EXISTS sessions_cwd ON sessions(cwd, updated_at);
             CREATE TABLE IF NOT EXISTS messages (
                 session_id TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 id TEXT NOT NULL,
                 time INTEGER,
                 data TEXT NOT NULL,
                 PRIMARY KEY (session_id, seq)
             );
             CREATE INDEX IF NOT EXISTS messages_id ON messages(session_id, id);
             PRAGMA user_version = 1;
             COMMIT;",
        )
        .map_err(|e| format!("creating the schema failed: {e}"))?;
    }
    if v < 2 {
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE sessions ADD COLUMN parent TEXT;
             UPDATE sessions SET parent = json_extract(info, '$.parent') WHERE json_valid(info);
             CREATE INDEX IF NOT EXISTS sessions_parent ON sessions(parent, updated_at);
             PRAGMA user_version = 2;
             COMMIT;",
        )
        .map_err(|e| format!("migrating the schema to v2 failed: {e}"))?;
    }
    if v < 3 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "DROP INDEX IF EXISTS sessions_updated;
             CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at DESC);
             DROP INDEX IF EXISTS sessions_cwd;
             CREATE INDEX IF NOT EXISTS sessions_cwd ON sessions(cwd, updated_at DESC);
             DROP INDEX IF EXISTS sessions_parent;
             CREATE INDEX IF NOT EXISTS sessions_parent ON sessions(parent, updated_at DESC);
             CREATE INDEX IF NOT EXISTS sessions_name_nocase ON sessions(name COLLATE NOCASE);
             ALTER TABLE sessions ADD COLUMN stashed_resume TEXT;
             ALTER TABLE messages ADD COLUMN layout_meta TEXT;
             CREATE VIRTUAL TABLE IF NOT EXISTS sessions_fts USING fts5(
                 id UNINDEXED, title, name, cwd, session_id, parent, tokenize='trigram'
             );
             CREATE TRIGGER IF NOT EXISTS sessions_ai AFTER INSERT ON sessions BEGIN
                 INSERT INTO sessions_fts(rowid, id, title, name, cwd, session_id, parent)
                 VALUES (
                     new.rowid,
                     new.id,
                     COALESCE(new.title, ''),
                     COALESCE(new.name, ''),
                     COALESCE(new.cwd, ''),
                     COALESCE(new.id, ''),
                     COALESCE(new.parent, '')
                 );
             END;
             CREATE TRIGGER IF NOT EXISTS sessions_au AFTER UPDATE OF title, name, cwd, parent ON sessions BEGIN
                 DELETE FROM sessions_fts WHERE rowid = old.rowid;
                 INSERT INTO sessions_fts(rowid, id, title, name, cwd, session_id, parent)
                 VALUES (
                     new.rowid,
                     new.id,
                     COALESCE(new.title, ''),
                     COALESCE(new.name, ''),
                     COALESCE(new.cwd, ''),
                     COALESCE(new.id, ''),
                     COALESCE(new.parent, '')
                 );
             END;
             CREATE TRIGGER IF NOT EXISTS sessions_ad AFTER DELETE ON sessions BEGIN
                 DELETE FROM sessions_fts WHERE rowid = old.rowid;
             END;
             DELETE FROM sessions_fts;
             INSERT INTO sessions_fts(rowid, id, title, name, cwd, session_id, parent)
             SELECT rowid, id, COALESCE(title, ''), COALESCE(name, ''), COALESCE(cwd, ''), COALESCE(id, ''), COALESCE(parent, '')
             FROM sessions;
             CREATE TABLE IF NOT EXISTS session_groups (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 locked INTEGER NOT NULL DEFAULT 0,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS session_group_members (
                 group_id TEXT NOT NULL REFERENCES session_groups(id) ON DELETE CASCADE,
                 session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                 position INTEGER NOT NULL,
                 PRIMARY KEY (group_id, session_id)
             );
             CREATE INDEX IF NOT EXISTS session_group_members_session ON session_group_members(session_id);",
        )
        .map_err(|e| format!("migrating the schema to v3 failed: {e}"))?;

        {
            let mut sel = tx.prepare("SELECT session_id, seq, data FROM messages")?;
            let mut upd = tx.prepare(
                "UPDATE messages SET layout_meta = ?1 WHERE session_id = ?2 AND seq = ?3",
            )?;
            let mut rows = sel.query([])?;
            while let Some(row) = rows.next()? {
                let sid: String = row.get(0)?;
                let seq: i64 = row.get(1)?;
                let data: String = row.get(2)?;
                match serde_json::from_str::<Message>(&data) {
                    Ok(m) => {
                        let meta =
                            serde_json::to_string(&compute_layout_meta(seq.max(0) as u64, &m))?;
                        upd.execute(params![meta, sid, seq])?;
                    }
                    Err(e) => {
                        tracing::warn!(session = %sid, seq, "v3 migration skipping corrupt message layout_meta: {e}");
                    }
                }
            }
        }
        tx.execute_batch("PRAGMA user_version = 3;")
            .map_err(|e| format!("setting schema version 3 failed: {e}"))?;
        tx.commit()?;
    }
    if v < 4 {
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE sessions ADD COLUMN pinned_at INTEGER;
             CREATE INDEX IF NOT EXISTS sessions_pinned ON sessions(pinned_at DESC, updated_at DESC);
             PRAGMA user_version = 4;
             COMMIT;",
        )
        .map_err(|e| format!("migrating the schema to v4 failed: {e}"))?;
    }
    if v < 5 {
        conn.execute_batch(
            "BEGIN;
             ALTER TABLE sessions ADD COLUMN closed_at INTEGER;
             DROP INDEX IF EXISTS sessions_pinned;
             DROP INDEX IF EXISTS sessions_cwd;
             DROP INDEX IF EXISTS sessions_parent;
             CREATE INDEX sessions_pinned ON sessions(pinned_at DESC, COALESCE(closed_at, updated_at) DESC, id DESC);
             CREATE INDEX sessions_cwd ON sessions(cwd, pinned_at DESC, COALESCE(closed_at, updated_at) DESC, id DESC);
             CREATE INDEX sessions_parent ON sessions(parent, pinned_at DESC, COALESCE(closed_at, updated_at) DESC, id DESC);
             PRAGMA user_version = 5;
             COMMIT;",
        )
        .map_err(|e| format!("migrating the schema to v5 failed: {e}"))?;
    }
    if v < 6 {
        // Serialize concurrent v5 openers before deciding who creates the
        // identity. No scan, backfill, or rewrite of historical messages.
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
        let current: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match current {
            5 => {
                tx.execute_batch(
                    "CREATE TABLE attachment_store (
                         singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                         id TEXT NOT NULL,
                         bound INTEGER NOT NULL CHECK(bound IN (0,1))
                     );",
                )?;
                tx.execute(
                    "INSERT INTO attachment_store(singleton, id, bound) VALUES(1, ?1, 0)",
                    [crate::util::random_hex(32)],
                )?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            SCHEMA_VERSION => {}
            _ => {
                return Err(format!("unexpected schema version {current} during migration").into());
            }
        }
        tx.commit()?;
    }
    Ok(())
}

fn db_thread(data_dir: &Path, path: &Path, rx: mpsc::Receiver<Cmd>, needs_check: Arc<AtomicBool>) {
    #[cfg(test)]
    use final_probe::{Point as P, hit, observe};
    #[cfg(test)]
    let w3_end = w3_db::started(data_dir);
    let mut conn = match open(data_dir, path) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::error!("session store: {e}");
            None
        }
    };
    let mut opened = attachments::Opened::TextOnly;
    if let Some(db) = conn.as_mut() {
        if import_json(db, data_dir).is_err() {
            tracing::warn!("importing legacy JSON sessions failed");
        }
        match attachments::open(data_dir, db) {
            Ok(mode) => opened = mode,
            Err(_) => {
                tracing::error!("attachment startup failed to restore database settings");
                conn = None;
            }
        }
    }
    #[cfg(test)]
    let w3_depot = match &opened {
        attachments::Opened::Shared { depot: Some(d), .. } if w3_end.is_some() => {
            Some(Arc::downgrade(d))
        }
        _ => None,
    };
    let text_only = !opened.shared();
    needs_check.store(text_only, Ordering::Release);
    if conn
        .as_ref()
        .is_some_and(|db| opened.checkout(db).is_none())
    {
        tracing::warn!("attachment storage unavailable; check the matching database and mount");
    }
    let mut total_sessions: usize = conn
        .as_ref()
        .and_then(|c| {
            c.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0))
                .ok()
        })
        .map(|n| n.max(0) as usize)
        .unwrap_or(0);
    let mut cache: HashMap<String, Cached> = HashMap::new();
    while let Ok(first) = rx.recv() {
        #[cfg(test)]
        hit(path, "", P::FirstReceived);
        // Only coalesce compatible snapshots within an uninterrupted save run.
        let mut batch = vec![first];
        while let Ok(c) = rx.try_recv() {
            batch.push(c);
        }
        let skip = superseded_saves(&batch);
        #[cfg(test)]
        if let [
            _,
            Cmd::SaveLive(p, a, _),
            Cmd::SaveLive(q, b, _),
            Cmd::SaveChecked(_, c, _, _),
        ] = &batch[..]
            && Arc::ptr_eq(a, b)
            && Arc::ptr_eq(a, c)
            && p.window_start_seq > 0
            && q.window_start_seq == 0
            && !skip.iter().any(|&s| s)
        {
            hit(path, &p.info.id, P::Batch);
        }
        for (c, skip) in batch.into_iter().zip(skip) {
            let Some(db) = conn.as_mut() else {
                fail(c, &format!("{STORE_UNAVAILABLE} (see server log)"));
                continue;
            };
            match c {
                Cmd::Save(_) | Cmd::SaveLive(..) if skip =>
                {
                    #[cfg(test)]
                    if let Cmd::SaveLive(p, ..) = &c {
                        hit(path, &p.info.id, P::LiveSkipped);
                    }
                }
                cmd @ (Cmd::Save(_) | Cmd::SaveLive(..) | Cmd::SaveChecked(..)) => {
                    let (p, base, switches, reply) = match cmd {
                        Cmd::Save(p) => (p, None, Vec::new(), None),
                        Cmd::SaveLive(p, base, edits) => (p, Some(base), edits, None),
                        Cmd::SaveChecked(p, base, edits, r) => (p, Some(base), edits, Some(r)),
                        _ => unreachable!(),
                    };
                    #[cfg(test)]
                    if base.is_some() {
                        hit(
                            path,
                            &p.info.id,
                            if reply.is_some() {
                                P::CheckedStart
                            } else {
                                P::LiveStart
                            },
                        );
                    }
                    let result = if text_only {
                        let b = base.clone().unwrap_or_else(TextBase::fresh);
                        commit_save(
                            db,
                            &mut cache,
                            &mut total_sessions,
                            &p,
                            Some(&b),
                            true,
                            &switches,
                        )
                    } else if let Some(b) = &base {
                        commit_save(
                            db,
                            &mut cache,
                            &mut total_sessions,
                            &p,
                            Some(b),
                            false,
                            &switches,
                        )
                    } else {
                        let saved = save(db, &mut cache, &mut total_sessions, &p);
                        if saved.is_err() {
                            cache.remove(&p.info.id);
                            tracing::warn!(
                                "persisting session failed; check storage before closing"
                            );
                        }
                        continue;
                    }
                    .and_then(|done| {
                        if reply.is_some() {
                            #[cfg(test)]
                            hit(path, &p.info.id, P::BeforeCheck);
                            check_text_save(db, base.as_deref().ok_or_else(conflict)?)?;
                        }
                        Ok(done)
                    });
                    #[cfg(test)]
                    if reply.is_some()
                        && let Some(b) = &base
                        && b.w3_close.get().is_some()
                    {
                        b.observe_w3_checked(&p, text_only, &result, db.is_autocommit());
                    }
                    #[cfg(test)]
                    {
                        if result.as_ref().is_err_and(|e| e.0 == "probe-abort") {
                            hit(path, &p.info.id, P::Aborted);
                        }
                        observe(
                            &p.info.id,
                            P::BeforeCleanup,
                            &cache,
                            total_sessions,
                            base.as_deref(),
                        );
                        hit(path, &p.info.id, P::BeforeCleanup);
                    }
                    if result.is_err() {
                        if let Some(b) = &base {
                            b.mark_conflict();
                            if let Ok(mut state) = b.state.lock() {
                                *state = TextState::Conflict;
                            }
                        }
                        cache.remove(&p.info.id);
                        tracing::warn!("persisting session failed; check storage before closing");
                    }
                    #[cfg(test)]
                    {
                        observe(
                            &p.info.id,
                            P::AfterCleanup,
                            &cache,
                            total_sessions,
                            base.as_deref(),
                        );
                        hit(path, &p.info.id, P::AfterCleanup);
                    }
                    if let Some(r) = reply {
                        #[cfg(test)]
                        if result.is_ok() {
                            hit(path, &p.info.id, P::BeforeAnswer);
                        }
                        answer(r, result.map_err(|_| conflict()));
                        #[cfg(test)]
                        hit(path, &p.info.id, P::Answered);
                    }
                }
                Cmd::CheckTextSave(base, r) => {
                    let result = check_text_save(db, &base);
                    if result.is_err() {
                        base.mark_conflict();
                    }
                    answer(r, result.map_err(|_| conflict()));
                }
                Cmd::ReferenceLease(r) => answer(r, Ok(opened.shared())),
                Cmd::CheckStash(id, r) => {
                    let result = if text_only {
                        db.unchecked_transaction()
                            .map_err(StoreError::from)
                            .and_then(|tx| {
                                if exists(&tx, &id)? {
                                    check_stash(&tx, &id)
                                } else {
                                    Ok(())
                                }
                            })
                    } else {
                        Ok(())
                    };
                    answer(r, result.map_err(|_| conflict()));
                }
                Cmd::CheckDelete(id, r) => {
                    let result = if text_only {
                        db.unchecked_transaction()
                            .map_err(StoreError::from)
                            .and_then(|tx| check_text_delete(&tx, &id))
                    } else {
                        Ok(())
                    };
                    answer(r, result.map_err(|_| conflict()));
                }
                Cmd::Load(id, r) => answer(r, load_plain(db, &mut cache, &id, text_only)),
                Cmd::LoadForLive(id, r) => {
                    let result = load_for_live(db, &mut cache, &id, text_only);
                    answer(r, result.map_err(|_| conflict()));
                }
                Cmd::LoadMessage(sid, mid, upper, r) => {
                    answer(
                        r,
                        read_snapshot(db, |db| {
                            let mut row = load_message(db, &sid, &mid, upper)?;
                            if let Some((_, m)) = &mut row {
                                project(std::slice::from_mut(m), text_only)?;
                            }
                            Ok(row)
                        }),
                    );
                }
                Cmd::LoadMessagesRange(sid, start, end, r) => {
                    answer(
                        r,
                        load_messages_range(db, &sid, start, end).and_then(|mut messages| {
                            project(&mut messages, text_only)?;
                            Ok(messages)
                        }),
                    );
                }
                Cmd::LoadMessagesRangeStrict(sid, start, end, r) => {
                    let result =
                        read_snapshot(db, |db| load_messages_range_strict(db, &sid, start, end))
                            .and_then(|mut range| {
                                project(&mut range.messages, text_only)?;
                                Ok(range)
                            });
                    answer(r, result.map_err(|_| conflict()));
                }
                Cmd::LoadDisplayRange(sid, start, end, w, r) => {
                    answer(
                        r,
                        read_snapshot(db, |db| load_display_range(db, &sid, start, end, w)),
                    );
                }
                Cmd::LoadMessagesBefore {
                    session_id,
                    before_seq,
                    limit,
                    max_bytes,
                    window,
                    reply,
                } => {
                    answer(
                        reply,
                        read_snapshot(db, |db| {
                            load_messages_before(
                                db,
                                &session_id,
                                before_seq,
                                limit,
                                max_bytes,
                                window,
                            )
                        }),
                    );
                }
                Cmd::MessageSeq(sid, mid, upper, r) => {
                    answer(
                        r,
                        read_snapshot(db, |db| message_seq(db, &sid, &mid, upper)),
                    );
                }
                Cmd::CheckPrefix(sid, w, ids, r) => {
                    answer(r, read_snapshot(db, |db| check_prefix(db, &sid, w, &ids)));
                }
                Cmd::LastHumanSeqBefore(sid, before_seq, r) => {
                    answer(r, last_human_seq_before(db, &sid, before_seq));
                }
                Cmd::CompactionSeqBefore(sid, before_seq, r) => {
                    answer(r, compaction_seq_before(db, &sid, before_seq));
                }
                Cmd::Exists(id, r) => {
                    answer(r, exists(db, &id));
                }
                Cmd::ResolveId(q, r) => {
                    answer(r, resolve_id(db, &q));
                }
                Cmd::IdsByName(name, r) => {
                    answer(r, ids_by_name(db, &name));
                }
                Cmd::ResolveSessions {
                    queries,
                    exclude_live_ids,
                    reply,
                } => {
                    answer(reply, resolve_sessions(db, &queries, &exclude_live_ids));
                }
                Cmd::CountExcluding {
                    creator,
                    creator_ids,
                    exclude_ids,
                    reply,
                } => {
                    answer(
                        reply,
                        count_excluding(
                            db,
                            total_sessions,
                            creator.as_deref(),
                            &creator_ids,
                            &exclude_ids,
                        ),
                    );
                }
                Cmd::PageExcluding {
                    creator,
                    creator_ids,
                    exclude_ids,
                    limit,
                    offset,
                    reply,
                } => {
                    answer(
                        reply,
                        page_excluding(
                            db,
                            total_sessions,
                            creator.as_deref(),
                            &creator_ids,
                            &exclude_ids,
                            limit,
                            offset,
                        ),
                    );
                }
                Cmd::PageForExcluding {
                    filter,
                    limit,
                    offset,
                    reply,
                } => {
                    answer(
                        reply,
                        page_for_excluding(db, total_sessions, &filter, limit, offset),
                    );
                }
                Cmd::TotalExcluding { exclude_ids, reply } => {
                    answer(reply, total_history(db, total_sessions, &exclude_ids));
                }
                Cmd::List {
                    cwd,
                    creator,
                    extra_creator_ids,
                    query,
                    limit,
                    exclude_ids,
                    reply,
                } => {
                    answer(
                        reply,
                        list(
                            db,
                            cwd.as_deref(),
                            creator.as_deref(),
                            &extra_creator_ids,
                            query.as_deref(),
                            limit,
                            &exclude_ids,
                        ),
                    );
                }
                Cmd::Infos(ids, r) => {
                    answer(r, infos(db, &ids));
                }
                Cmd::DeleteSession(id, r) => {
                    #[cfg(test)]
                    hit(path, &id, P::Delete);
                    cache.remove(&id);
                    answer(r, delete(db, &mut total_sessions, &id, text_only));
                }
                Cmd::SetPinned(id, pinned_at, r) => {
                    cache.remove(&id);
                    answer(r, set_pinned(db, &id, pinned_at));
                }
                Cmd::SetStashedResume(id, resume, r) => {
                    answer(r, set_stashed_resume(db, &id, resume.as_deref(), text_only));
                }
                Cmd::TakeStashedResume(id, r) => {
                    answer(r, take_stashed_resume(db, &id, text_only));
                }
                Cmd::ListGroups(r) => {
                    answer(r, list_groups_raw(db));
                }
                Cmd::CreateGroup {
                    id,
                    name,
                    session_ids,
                    reply,
                } => {
                    answer(reply, create_group(db, &id, &name, &session_ids));
                }
                Cmd::RenameGroup {
                    group_id,
                    name,
                    reply,
                } => {
                    answer(reply, rename_group(db, &group_id, &name));
                }
                Cmd::SetGroupLocked {
                    group_id,
                    locked,
                    reply,
                } => {
                    answer(reply, set_group_locked(db, &group_id, locked));
                }
                Cmd::DeleteGroup { group_id, reply } => {
                    answer(reply, delete_group(db, &group_id));
                }
                Cmd::AddToGroup {
                    group_id,
                    session_id,
                    position,
                    reply,
                } => {
                    answer(reply, add_to_group(db, &group_id, &session_id, position));
                }
                Cmd::MoveGroupMember {
                    from_group_id,
                    to_group_id,
                    session_id,
                    position,
                    reply,
                } => {
                    answer(
                        reply,
                        move_group_member(
                            db,
                            from_group_id.as_deref(),
                            &to_group_id,
                            &session_id,
                            position,
                        ),
                    );
                }
                Cmd::RemoveFromGroup {
                    group_id,
                    session_id,
                    reply,
                } => {
                    answer(reply, remove_from_group(db, &group_id, &session_id));
                }
                Cmd::MergeGroups {
                    source_group_id,
                    target_group_id,
                    reply,
                } => {
                    answer(reply, merge_groups(db, &source_group_id, &target_group_id));
                }
                Cmd::FinishRestoreGroup {
                    group_id,
                    consumed,
                    reply,
                } => {
                    answer(reply, finish_restore_group(db, &group_id, &consumed));
                }
                Cmd::RetireHandoff(claim, r) => {
                    let result = opened.checkout(db).ok_or_else(conflict).and_then(|depot| {
                        attachments::retire_checked(depot, db, &claim).map_err(|_| conflict())
                    });
                    answer(r, result);
                }
                Cmd::Attachments(r) => {
                    let result = opened
                        .checkout(db)
                        .cloned()
                        .ok_or_else(|| StoreError(attachments::Failure::Unavailable.message()));
                    answer(r, result);
                }
                Cmd::Flush(r) => {
                    #[cfg(test)]
                    hit(path, "", P::Flush);
                    answer(r, Ok(()));
                }
                Cmd::Close(r) => {
                    needs_check.store(true, Ordering::Release);
                    conn = None;
                    cache.clear();
                    opened = attachments::Opened::TextOnly;
                    answer(r, Ok(()));
                }
            }
            if text_only {
                cache.clear();
            }
        }
    }
    needs_check.store(true, Ordering::Release);
    drop(conn);
    drop(cache);
    drop(opened);
    #[cfg(test)]
    if w3_depot.is_none_or(|d| d.upgrade().is_none()) {
        w3_db::retired(w3_end);
    }
}

/// Never coalesce across a read, an acknowledgement, a changed base or a window shift.
fn superseded_saves(batch: &[Cmd]) -> Vec<bool> {
    let mut skip = vec![false; batch.len()];
    for (i, current) in batch.iter().enumerate() {
        for later in &batch[i + 1..] {
            let (p, q) = match (current, later) {
                (Cmd::Save(p), Cmd::Save(q)) => (p, q),
                // A later snapshot cannot prove the rewrite made by this one.
                (Cmd::SaveLive(p, a, edits), Cmd::SaveLive(q, b, _))
                    if edits.is_empty() && Arc::ptr_eq(a, b) =>
                {
                    (p, q)
                }
                _ => break,
            };
            if q.info.id == p.info.id {
                skip[i] = q.window_start_seq == p.window_start_seq
                    && (!p.force_persist || q.force_persist)
                    && (p.messages.is_empty() || !q.messages.is_empty());
                break;
            }
        }
    }
    skip
}

/// Sends the result to the caller. A dropped receiver means the caller stopped waiting.
fn answer<T>(reply: Reply<T>, result: DbResult<T>) {
    let _ = reply.send(result.map_err(|e| e.0));
}

fn fail(c: Cmd, msg: &str) {
    let m = StoreError(msg.to_string());
    match c {
        Cmd::Save(_) => {}
        Cmd::SaveLive(_, base, _) => base.mark_conflict(),
        Cmd::SaveChecked(_, base, _, r) => {
            base.mark_conflict();
            answer(r, Err(conflict()));
        }
        Cmd::CheckTextSave(base, r) => {
            base.mark_conflict();
            answer(r, Err(m));
        }
        Cmd::ReferenceLease(r) => answer(r, Err(m)),
        Cmd::CheckStash(_, r) | Cmd::CheckDelete(_, r) => answer(r, Err(m)),
        Cmd::LoadForLive(_, r) => answer(r, Err(m)),
        Cmd::LoadMessagesRangeStrict(_, _, _, r) => answer(r, Err(m)),
        Cmd::LoadDisplayRange(_, _, _, _, r) => answer(r, Err(m)),
        Cmd::Load(_, r) => answer(r, Err(m)),
        Cmd::LoadMessage(_, _, _, r) => answer(r, Err(m)),
        Cmd::CheckPrefix(_, _, _, r) => answer(r, Err(m)),
        Cmd::LoadMessagesRange(_, _, _, r) => answer(r, Err(m)),
        Cmd::LoadMessagesBefore { reply, .. } => answer(reply, Err(m)),
        Cmd::MessageSeq(_, _, _, r) | Cmd::LastHumanSeqBefore(_, _, r) => answer(r, Err(m)),
        Cmd::CompactionSeqBefore(_, _, r) => answer(r, Err(m)),
        Cmd::Exists(_, r) => answer(r, Err(m)),
        Cmd::ResolveId(_, r) => answer(r, Err(m)),
        Cmd::IdsByName(_, r) => answer(r, Err(m)),
        Cmd::ResolveSessions { reply, .. } => answer(reply, Err(m)),
        Cmd::CountExcluding { reply, .. } => answer(reply, Err(m)),
        Cmd::TotalExcluding { reply, .. } => answer(reply, Err(m)),
        Cmd::PageExcluding { reply, .. } | Cmd::List { reply, .. } => answer(reply, Err(m)),
        Cmd::PageForExcluding { reply, .. } => answer(reply, Err(m)),
        Cmd::Infos(_, r) => answer(r, Err(m)),
        Cmd::DeleteSession(_, r) => answer(r, Err(m)),
        Cmd::Attachments(r) => answer(r, Err(m)),
        Cmd::RetireHandoff(_, r) => answer(r, Err(m)),
        Cmd::Flush(r) => answer(r, Err(m)),
        Cmd::SetPinned(_, _, r) => answer(r, Err(m)),
        Cmd::SetStashedResume(_, _, r) => answer(r, Err(m)),
        Cmd::TakeStashedResume(_, r) => answer(r, Err(m)),
        Cmd::ListGroups(r)
        | Cmd::CreateGroup { reply: r, .. }
        | Cmd::RenameGroup { reply: r, .. }
        | Cmd::SetGroupLocked { reply: r, .. }
        | Cmd::DeleteGroup { reply: r, .. }
        | Cmd::AddToGroup { reply: r, .. }
        | Cmd::MoveGroupMember { reply: r, .. }
        | Cmd::RemoveFromGroup { reply: r, .. }
        | Cmd::MergeGroups { reply: r, .. }
        | Cmd::FinishRestoreGroup { reply: r, .. } => answer(r, Err(m)),
        Cmd::Close(r) => answer(r, Ok(())),
    }
}

fn exists(db: &Connection, id: &str) -> DbResult<bool> {
    let row = db
        .query_row("SELECT 1 FROM sessions WHERE id = ?1", [id], |_| Ok(()))
        .optional()?;
    Ok(row.is_some())
}

fn save(
    db: &mut Connection,
    cache: &mut HashMap<String, Cached>,
    total_sessions: &mut usize,
    p: &Persisted,
) -> DbResult<()> {
    commit_save(db, cache, total_sessions, p, None, false, &[]).map(|_| ())
}

struct StagedSave {
    sid: String,
    next: TextState,
    last: LastSave,
    cached: Option<Cached>,
    total: Option<usize>,
}

fn commit_save(
    db: &mut Connection,
    cache: &mut HashMap<String, Cached>,
    total_sessions: &mut usize,
    p: &Persisted,
    base: Option<&TextBase>,
    text_only: bool,
    switches: &[Rewrite],
) -> DbResult<SaveResult> {
    ensure(base.is_none_or(|b| !b.conflicted()))?;
    #[cfg(test)]
    let path = PathBuf::from(db.path().unwrap_or_default());
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let staged = stage_save(&tx, p, base, text_only, switches)?;
    #[cfg(test)]
    {
        let point = final_probe::Point::Staged;
        final_probe::observe(&p.info.id, point, cache, *total_sessions, base);
        final_probe::hit(&path, &p.info.id, point);
    }
    ensure(base.is_none_or(|b| !b.conflicted()))?;
    tx.commit()?;
    #[cfg(test)]
    {
        let point = final_probe::Point::Committed;
        final_probe::observe(&p.info.id, point, cache, *total_sessions, base);
        final_probe::hit(&path, &p.info.id, point);
    }
    publish_save(staged, base, cache, total_sessions)
}

// Only the database thread publishes a staged result, once, after outer COMMIT.
fn publish_save(
    staged: StagedSave,
    base: Option<&TextBase>,
    cache: &mut HashMap<String, Cached>,
    total_sessions: &mut usize,
) -> DbResult<SaveResult> {
    let StagedSave {
        sid,
        next,
        last,
        cached,
        total,
    } = staged;
    let result = last.result;
    if let Some(b) = base {
        ensure(b.bind(&sid))?;
        let mut state = b.state.lock().map_err(|_| conflict())?;
        let mut saved = b.last.lock().map_err(|_| conflict())?;
        *state = next;
        *saved = Some(last);
    }
    match cached {
        Some(c) if cache.get(&sid) != Some(&c) => {
            cache.insert(sid, c);
        }
        None => {
            cache.remove(&sid);
        }
        _ => {}
    }
    if let Some(n) = total {
        *total_sessions = n;
    }
    ensure(base.is_none_or(|b| !b.conflicted()))?;
    Ok(result)
}

const PARENT: &str =
    "SELECT id,info,cwd,title,name,created_at,updated_at,extra,parent,pinned_at,closed_at
    FROM sessions WHERE id=?1";

fn parent_seal(db: &Connection, sid: &str) -> DbResult<[u8; 32]> {
    let mut stmt = db.prepare_cached(PARENT)?;
    let mut rows = stmt.query([sid])?;
    let row = rows.next()?.ok_or_else(conflict)?;
    let info: SessionInfo =
        serde_json::from_str(row.get_ref(1)?.as_str().map_err(|_| conflict())?)?;
    ensure(info.id == sid)?;
    let mut hash = Sha256::new().chain_update(b"ref/store/parent/v1\0");
    hash_columns(&mut hash, row, 11)?;
    Ok(hash.finalize().into())
}

fn parent_values(db: &Connection, sid: &str) -> DbResult<Vec<SqlValue>> {
    Ok(db
        .prepare_cached(PARENT)?
        .query_row([sid], |row| (0..11).map(|i| row.get(i)).collect())?)
}

fn write_parent(
    tx: &rusqlite::Transaction<'_>,
    p: &Persisted,
    extra: &Extra,
    fresh: bool,
) -> DbResult<Vec<SqlValue>> {
    let i = &p.info;
    let mut values = vec![
        SqlValue::Text(i.id.clone()),
        serde_json::to_string(i)?.into(),
        i.cwd.clone().into(),
        i.title.clone().into(),
        i.name.clone().into(),
        i.created_at.into(),
        i.updated_at.into(),
        serde_json::to_string(extra)?.into(),
        i.parent.clone().into(),
        i.pinned_at.into(),
        i.closed_at.into(),
    ];
    if fresh {
        ensure(tx.execute("INSERT INTO sessions(id,info,cwd,title,name,created_at,updated_at,extra,parent,pinned_at,closed_at)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)", params_from_iter(&values))? == 1)?;
    } else {
        let old = parent_values(tx, &i.id)?;
        // Preserve compatible encodings, including fields ignored by this reader.
        if let SqlValue::Text(raw) = &old[1]
            && serde_json::from_str::<SessionInfo>(raw)? == *i
        {
            values[1] = old[1].clone();
        }
        let same_extra = match &old[7] {
            SqlValue::Null => *extra == Extra::default(),
            SqlValue::Text(raw) => {
                serde_json::from_str::<Extra>(raw).is_ok_and(|old| old == *extra)
            }
            _ => false,
        };
        if same_extra {
            values[7] = old[7].clone();
        }
        let mut changed = Vec::new();
        let mut args = vec![&values[0]];
        for (idx, column) in [
            "id",
            "info",
            "cwd",
            "title",
            "name",
            "created_at",
            "updated_at",
            "extra",
            "parent",
            "pinned_at",
            "closed_at",
        ]
        .into_iter()
        .enumerate()
        .skip(1)
        {
            if old[idx] != values[idx] {
                args.push(&values[idx]);
                changed.push(format!("{column}=?{}", args.len()));
            }
        }
        if !changed.is_empty() {
            let sql = format!("UPDATE sessions SET {} WHERE id=?1", changed.join(","));
            ensure(tx.execute(&sql, params_from_iter(args))? == 1)?;
        }
    }
    Ok(values)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TailOp {
    Keep,
    LayoutOnly,
    Replace,
}

// Prove retention independently of the new shared stamp. Include the physical
// sequence and SQLite storage classes, even for a legacy NULL timestamp.
fn seal_kept(hash: &mut Sha256, row: &rusqlite::Row<'_>, op: TailOp) -> DbResult<()> {
    let columns = match op {
        TailOp::Keep => 5,
        TailOp::LayoutOnly => 4,
        TailOp::Replace => return Ok(()),
    };
    hash.update([columns as u8]);
    hash_columns(hash, row, columns)
}

// Stream raw columns, including unreadable data before W. Only the writable
// range is decoded, never the entire history to check a narrow live window.
fn shared_rows(
    db: &Connection,
    sid: &str,
    window: Option<&Persisted>,
    mut compare: impl FnMut(u64, &Message, Option<TailOp>, &rusqlite::Row<'_>) -> DbResult<()>,
) -> DbResult<(SharedStamp, [u8; 32])> {
    ensure(valid_id(sid))?;
    let w = window.map_or(0, |p| p.window_start_seq);
    let mut hash = Sha256::new()
        .chain_update(b"ref/store/shared/v1\0")
        .chain_update((sid.len() as u64).to_le_bytes())
        .chain_update(sid);
    let mut prefix = hash
        .clone()
        .chain_update(b"prefix\0")
        .chain_update(w.to_le_bytes());
    let mut ids = HashSet::new();
    let mut id_floor = 0;
    let mut end = 0u64;
    let mut stmt = db.prepare_cached(
        "SELECT seq,id,time,data,layout_meta FROM messages
        WHERE session_id=?1 ORDER BY seq",
    )?;
    let mut rows = stmt.query([sid])?;
    while let Some(row) = rows.next()? {
        let seq: u64 = row.get(0)?;
        let id: String = row.get(1)?;
        ensure(seq == end)?;
        end = seq.checked_add(1).ok_or_else(conflict)?;
        hash_columns(&mut hash, row, 5)?;
        if seq < w {
            hash_columns(&mut prefix, row, 5)?;
        } else if let Some(p) = window {
            let m: Message =
                serde_json::from_str(row.get_ref(3)?.as_str().map_err(|_| conflict())?)?;
            let meta: ref_proto::MessageLayoutMeta =
                serde_json::from_str(row.get_ref(4)?.as_str().map_err(|_| conflict())?)?;
            let time: Option<i64> = row.get(2)?;
            let actual = compute_layout_meta(seq, &m);
            ensure(
                m.id == id
                    && time.is_none_or(|v| v == m.time)
                    && meta.seq == seq
                    && meta.id == id
                    && meta.role == actual.role
                    && meta.source_kind == actual.source_kind,
            )?;
            let op = p
                .messages
                .get(usize::try_from(seq - w).map_err(|_| conflict())?)
                .map(|expected| {
                    if !crate::session::same_handoff_message(&m, expected) {
                        TailOp::Replace
                    } else if meta == actual {
                        TailOp::Keep
                    } else {
                        TailOp::LayoutOnly
                    }
                });
            // Check even a row scheduled for deletion: its ID cannot be recycled in the new tail.
            compare(seq, &m, op, row)?;
        }
        if !valid_id(&id) || !ids.insert(id) {
            id_floor = end;
        }
    }
    ensure(w <= end && i64::try_from(end).is_ok())?;
    hash.update(end.to_le_bytes());
    let stamp = SharedStamp {
        sid: sid.into(),
        end,
        id_floor,
        seal: hash.finalize().into(),
    };
    Ok((stamp, prefix.finalize().into()))
}

fn shared_stamp(db: &Connection, sid: &str) -> DbResult<SharedStamp> {
    parent_seal(db, sid)?;
    Ok(shared_rows(db, sid, None, |_, _, _, _| Ok(()))?.0)
}

fn check_text_save(db: &Connection, base: &TextBase) -> DbResult<()> {
    ensure(!base.conflicted())?;
    let state = base.state.lock().map_err(|_| conflict())?;
    let saved = base.last.lock().map_err(|_| conflict())?;
    let last = saved.as_ref().ok_or_else(conflict)?;
    ensure(base.sid.get() == Some(&last.sid))?;
    let tx = db.unchecked_transaction()?;
    match (&*state, last.result, last.shared_parent) {
        (TextState::Fresh, SaveResult::SkippedEmpty, None) => {
            ensure(!exists(&tx, &last.sid)? && physical_end(&tx, &last.sid)? == 0)?;
        }
        (TextState::Loaded(old), SaveResult::Committed, None) => {
            let (current, floor) = text_stamp(&tx, &last.sid)?;
            ensure(&current == old && floor == base.floor && current.id_floor == base.id_floor())?;
        }
        (TextState::Shared { stamp, window }, SaveResult::Committed, Some(parent)) => {
            ensure(
                stamp.id_floor == base.id_floor()
                    && stamp.id_floor <= *window
                    && parent_seal(&tx, &last.sid)? == parent
                    && &shared_rows(&tx, &last.sid, None, |_, _, _, _| Ok(()))?.0 == stamp,
            )?;
        }
        _ => return Err(conflict()),
    }
    tx.commit()?;
    ensure(!base.conflicted())
}

// Saves can skip intermediate states, but a call never goes back to an earlier phase.
fn tool_step(old: ref_proto::ToolState, new: ref_proto::ToolState) -> bool {
    use ref_proto::ToolState::*;
    if old == new {
        return true;
    }
    if old.is_final() {
        return false;
    }
    new.is_final()
        || matches!(
            (old, new),
            (Streaming, AwaitingPermission | Delayed | Running)
                | (AwaitingPermission, Delayed | Running)
                | (Delayed, Running)
        )
}

// Once the model has finished assembling the message, even a Streaming tool
// has fixed arguments. Only execution can still change its result.
fn stable_part(old: &ref_proto::Part, new: &ref_proto::Part) -> bool {
    use ref_proto::{Part, ToolState};
    match (old, new) {
        (
            Part::Text { text, time },
            Part::Text {
                text: next,
                time: next_time,
            },
        ) => text == next && time == next_time,
        (
            Part::Reasoning {
                text,
                time,
                time_end,
                provider_data,
            },
            Part::Reasoning {
                text: next,
                time: next_time,
                time_end: next_end,
                provider_data: next_data,
            },
        ) => {
            text == next && time == next_time && time_end == next_end && provider_data == next_data
        }
        (
            Part::Image { image, name },
            Part::Image {
                image: next,
                name: next_name,
            },
        ) => image == next && name == next_name,
        (
            Part::Tool {
                call_id,
                name,
                purpose,
                input,
                raw_input,
                provider_data,
                state,
                output,
                meta,
                images,
                time,
                time_end,
                run_at,
            },
            Part::Tool {
                call_id: next_id,
                name: next_name,
                purpose: next_purpose,
                input: next_input,
                raw_input: next_raw,
                provider_data: next_data,
                state: next_state,
                output: next_output,
                meta: next_meta,
                images: next_images,
                time: next_time,
                time_end: next_end,
                run_at: next_run_at,
            },
        ) => {
            if call_id != next_id
                || name != next_name
                || purpose != next_purpose
                || input != next_input
                || raw_input != next_raw
                || provider_data != next_data
            {
                return false;
            }
            if state.is_final() {
                return state == next_state
                    && output == next_output
                    && meta == next_meta
                    && images == next_images
                    && time == next_time
                    && time_end == next_end
                    && run_at == next_run_at;
            }
            // Entering Running resets the start time, even if we only see the final result.
            let may_start = *state != ToolState::Running
                && (*next_state == ToolState::Running || next_state.is_final());
            if !tool_step(*state, *next_state) || (time != next_time && !may_start) {
                return false;
            }
            if next_state.is_final() {
                return next_run_at.is_none() && (images.is_empty() || images == next_images);
            }
            output == next_output
                && images == next_images
                && time_end == next_end
                && (meta == next_meta || *next_state == ToolState::Running)
                && (run_at == next_run_at
                    || *next_state == ToolState::Delayed
                    || next_run_at.is_none())
        }
        _ => false,
    }
}

// Compare by retained ID, not by physical row. Only the old snapshot can
// establish whether the model is still assembling blocks.
fn same_live_binding(old: &Message, new: &Message) -> bool {
    use ref_proto::{MessageSource, Part, Role, ToolState};
    if old.time != new.time || !crate::engine::same_prompt(old, new) {
        return false;
    }
    let may_inject = old.goal_context.is_none()
        && old.role == Role::User
        && matches!(
            old.source,
            MessageSource::Human
                | MessageSource::Spawn { .. }
                | MessageSource::Peer { .. }
                | MessageSource::Compaction
        );
    if old.goal_context != new.goal_context && !may_inject {
        return false;
    }
    if old.role == Role::Assistant {
        if old.model != new.model || old.agent != new.agent {
            return false;
        }
        if old.time_end.is_none()
            && old.error.is_none()
            && !old.parts.iter().any(
                |part| matches!(part, Part::Tool { state, .. } if *state != ToolState::Streaming),
            )
        {
            // Final reconciliation may replace provisional text, signatures and call IDs.
            return old.parts.iter().enumerate().all(|(i, part)| match part {
                Part::Tool {
                    call_id,
                    name,
                    images,
                    ..
                } if !images.is_empty() => {
                    matches!(new.parts.get(i), Some(Part::Tool {
                        call_id: next_id, name: next_name, images: next_images, ..
                    }) if call_id == next_id && name == next_name && images == next_images)
                }
                _ => true,
            });
        }
    }
    // run_task may record an abort after the model finished, filling only a missing end time.
    let aborted = old.role == Role::Assistant
        && old.error.is_none()
        && new.error.as_deref() == Some(crate::engine::ABORTED_ERROR)
        && new.time_end.is_some();
    old.usage == new.usage
        && (old.error == new.error || aborted)
        && (old.time_end == new.time_end || (aborted && old.time_end.is_none()))
        && old.parts.len() == new.parts.len()
        && old
            .parts
            .iter()
            .zip(&new.parts)
            .all(|(a, b)| stable_part(a, b))
}

fn stage_save(
    tx: &rusqlite::Transaction<'_>,
    p: &Persisted,
    base: Option<&TextBase>,
    text_only: bool,
    switches: &[Rewrite],
) -> DbResult<StagedSave> {
    let sid = p.info.id.as_str();
    ensure(valid_id(sid) && base.is_none_or(|b| b.bind(sid)))?;
    let state = base
        .map(|b| b.state.lock().map_err(|_| conflict()))
        .transpose()?;
    let previous = state.as_deref().unwrap_or(&TextState::Fresh);
    let w = p.window_start_seq;
    let n = w
        .checked_add(u64::try_from(p.messages.len()).map_err(|_| conflict())?)
        .ok_or_else(conflict)?;
    let id_floor = base.map_or(0, TextBase::id_floor);
    ensure(i64::try_from(n).is_ok() && id_floor <= w)?;
    let ids: Vec<_> = p.messages.iter().map(|m| m.id.clone()).collect();
    check_prefix(tx, sid, w, &ids)?;
    let fresh = !exists(tx, sid)?;
    #[cfg(test)]
    tests::pause_after_probe(sid);
    let floor = base.map_or(0, TextBase::floor);
    let first = w.max(floor);
    let positions: HashMap<_, _> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut retained = None;
    let mut check_old = |seq: u64, m: &Message| -> DbResult<()> {
        if let Some(&idx) = positions.get(m.id.as_str()) {
            ensure(retained.is_none_or(|prev| prev < idx))?;
            retained = Some(idx);
            // Preserve the public full-history editor contract for a unique
            // same-position row only. Live writers always supply their base.
            let edit = base.is_none() && w == 0 && seq == idx as u64;
            let new = &p.messages[idx];
            let accepted = edit
                || same_live_binding(m, new)
                || (seq == w + idx as u64 && Rewrite::permits(switches, seq, m, new));
            #[cfg(test)]
            if !accepted {
                final_probe::hit(
                    Path::new(tx.path().unwrap_or_default()),
                    sid,
                    final_probe::Point::BindingRejected,
                );
            }
            ensure(accepted)?;
        }
        Ok(())
    };
    let mut ops = Vec::new();
    let kept_domain = || {
        Sha256::new()
            .chain_update(b"ref/store/kept/v1\0")
            .chain_update((sid.len() as u64).to_le_bytes())
            .chain_update(sid)
            .chain_update(w.to_le_bytes())
    };
    let mut kept = kept_domain();
    let mut kept_count = 0usize;
    let mut prefix = None;
    let end = if text_only {
        match previous {
            TextState::Fresh if fresh => 0,
            TextState::Loaded(old) if !fresh => {
                let (current, current_floor) = text_stamp_with(tx, sid, |seq, m| {
                    if seq >= first {
                        check_old(seq, m.ok_or_else(conflict)?)?;
                    }
                    Ok(())
                })?;
                ensure(&current == old && current_floor == floor && current.id_floor == id_floor)?;
                old.end
            }
            _ => return Err(conflict()),
        }
    } else {
        ensure(floor == 0 && matches!(previous, TextState::Fresh | TextState::Shared { .. }))?;
        if fresh {
            ensure(!matches!(previous, TextState::Shared { window, .. } if *window != 0))?;
            0
        } else {
            parent_seal(tx, sid)?;
            let (current, raw) = shared_rows(tx, sid, Some(p), |seq, m, op, row| {
                check_old(seq, m)?;
                if let Some(op) = op {
                    seal_kept(&mut kept, row, op)?;
                    kept_count += usize::from(op != TailOp::Replace);
                    ops.push(op);
                }
                Ok(())
            })?;
            ensure(current.id_floor == id_floor)?;
            match previous {
                TextState::Shared { window, stamp } => {
                    ensure(*window >= id_floor && stamp == &current)?;
                }
                _ => ensure(w == 0 && id_floor == 0)?,
            }
            prefix = Some(raw);
            current.end
        }
    };
    ensure(w <= end && n >= floor)?;
    if !text_only {
        ensure(ops.len() == usize::try_from(end.min(n) - w).map_err(|_| conflict())?)?;
    }
    let mut last = LastSave {
        sid: sid.into(),
        result: SaveResult::Committed,
        shared_parent: None,
    };
    if fresh {
        ensure(w == 0 && physical_end(tx, sid)? == 0)?;
        if n == 0 && !p.force_persist {
            last.result = SaveResult::SkippedEmpty;
            return Ok(StagedSave {
                sid: sid.into(),
                next: TextState::Fresh,
                last,
                cached: None,
                total: None,
            });
        }
    }
    if text_only {
        prefix = Some(walk_rows(tx, sid, 0, first, |seq, m, state| {
            ensure(seq < w || matches!(state, IdState::First))?;
            if seq >= w {
                let mut source = m.ok_or_else(conflict)?;
                text_projection(&mut source)?;
                let idx = usize::try_from(seq - w).map_err(|_| conflict())?;
                ensure(crate::session::same_handoff_message(
                    &source,
                    &p.messages[idx],
                ))?;
            }
            Ok(())
        })?);
    }
    ensure(base.is_none_or(|b| !b.conflicted()))?;
    let extra = Extra {
        reported: p.reported,
        context_notice: p.context_notice,
        model_explicit: p.model_explicit,
    };
    let parent = write_parent(tx, p, &extra, fresh)?;
    write_tail(tx, p, first, end, text_only, &ops)?;
    ensure(parent_values(tx, sid)? == parent)?;
    let (next, cached) = if text_only {
        let (stamp, new_floor) = text_stamp_with(tx, sid, |seq, m| {
            if seq >= first {
                let idx = usize::try_from(seq - w).map_err(|_| conflict())?;
                let expected = p.messages.get(idx).ok_or_else(conflict)?;
                ensure(crate::session::same_handoff_message(
                    m.ok_or_else(conflict)?,
                    expected,
                ))?;
            }
            Ok(())
        })?;
        ensure(stamp.end == n && new_floor == floor && stamp.id_floor == id_floor)?;
        let raw = walk_rows(tx, sid, 0, first, |seq, _, state| {
            ensure(seq < w || matches!(state, IdState::First))
        })?;
        ensure(Some(raw) == prefix)?;
        (TextState::Loaded(stamp), None)
    } else {
        let mut after = kept_domain();
        let mut after_count = 0usize;
        let mut seen = 0usize;
        let (stamp, raw) = shared_rows(tx, sid, Some(p), |seq, _, op, row| {
            ensure(op == Some(TailOp::Keep))?;
            // Read back according to the pre-write plan, not the newly computed
            // Keep. Appended rows have no previous encoding to preserve.
            if seq < end {
                let original = *ops.get(seen).ok_or_else(conflict)?;
                seal_kept(&mut after, row, original)?;
                after_count += usize::from(original != TailOp::Replace);
            }
            seen = seen.checked_add(1).ok_or_else(conflict)?;
            Ok(())
        })?;
        ensure(
            seen == p.messages.len()
                && kept_count == after_count
                && kept.finalize() == after.finalize(),
        )?;
        ensure(
            stamp.end == n
                && stamp.id_floor == id_floor
                && prefix.is_none_or(|before| raw == before),
        )?;
        last.shared_parent = Some(parent_seal(tx, sid)?);
        let cached = Cached {
            info: hash_json(&(&p.info, &extra)),
            window_start_seq: w,
            msgs: p.messages.iter().map(hash_json).collect(),
        };
        (TextState::Shared { window: w, stamp }, Some(cached))
    };
    let total = if fresh {
        Some(tx.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))?)
    } else {
        None
    };
    ensure(base.is_none_or(|b| !b.conflicted()))?;
    Ok(StagedSave {
        sid: sid.into(),
        next,
        last,
        cached,
        total,
    })
}

fn write_tail(
    tx: &rusqlite::Transaction<'_>,
    p: &Persisted,
    first: u64,
    end: u64,
    text_only: bool,
    ops: &[TailOp],
) -> DbResult<()> {
    let sid = &p.info.id;
    let mut seq = first;
    let start = usize::try_from(first - p.window_start_seq).map_err(|_| conflict())?;
    for (idx, m) in p.messages.iter().enumerate().skip(start) {
        ensure(!text_only || attachments::valid_import(m))?;
        if !text_only && seq < end {
            match ops.get(idx).ok_or_else(conflict)? {
                TailOp::Keep => {
                    seq += 1;
                    continue;
                }
                TailOp::LayoutOnly => {
                    let layout = serde_json::to_string(&compute_layout_meta(seq, m))?;
                    let mut stmt = tx.prepare_cached(
                        "UPDATE messages SET layout_meta=?3 WHERE session_id=?1 AND seq=?2",
                    )?;
                    ensure(stmt.execute(params![sid, seq, layout])? == 1)?;
                    seq += 1;
                    continue;
                }
                TailOp::Replace => {}
            }
        }
        let data = serde_json::to_string(m)?;
        let meta = serde_json::to_string(&compute_layout_meta(seq, m))?;
        let statement = if seq < end {
            if text_only
                && tx.query_row(
                    "SELECT data=?3 FROM messages WHERE session_id=?1 AND seq=?2",
                    params![sid, seq, data],
                    |r| r.get::<_, bool>(0),
                )?
            {
                seq += 1;
                continue;
            }
            "UPDATE messages SET id=?3,time=?4,data=?5,layout_meta=?6 WHERE session_id=?1 AND seq=?2"
        } else {
            "INSERT INTO messages(session_id,seq,id,time,data,layout_meta) VALUES(?1,?2,?3,?4,?5,?6)"
        };
        ensure(
            tx.prepare_cached(statement)?
                .execute(params![sid, seq, m.id, m.time, data, meta])?
                == 1,
        )?;
        seq += 1;
    }
    if seq < end {
        let removed = tx.execute(
            "DELETE FROM messages WHERE session_id=?1 AND seq>=?2 AND seq<?3",
            params![sid, seq, end],
        )?;
        ensure(removed as u64 == end - seq)?;
    }
    Ok(())
}

fn hash_columns(hash: &mut Sha256, row: &rusqlite::Row<'_>, count: usize) -> DbResult<()> {
    use rusqlite::types::ValueRef;
    for i in 0..count {
        match row.get_ref(i)? {
            ValueRef::Null => hash.update([0]),
            ValueRef::Integer(v) => {
                hash.update([1]);
                hash.update(v.to_le_bytes());
            }
            ValueRef::Text(v) => {
                hash.update([2]);
                hash.update((v.len() as u64).to_le_bytes());
                hash.update(v);
            }
            _ => return Err(conflict()),
        }
    }
    Ok(())
}

enum IdState {
    First,
    Invalid,
    Repeat { unreadable: bool },
}

fn frozen_ids(db: &Connection, sid: &str, window: u64) -> DbResult<FrozenIds> {
    let mut frozen = FrozenIds::default();
    if window == 0 {
        return Ok(frozen);
    }
    let mut seen = HashSet::new();
    let mut next = 0;
    scan_keys(db, sid, window, |id, seq| {
        ensure(next == seq)?;
        next += 1;
        if !valid_id(id) {
            frozen.end = next;
        } else if !seen.insert(id.to_owned()) {
            frozen.repeated.insert(id.to_owned());
            frozen.end = next;
        }
        Ok(())
    })?;
    ensure(next == window)?;
    Ok(frozen)
}

fn walk_rows(
    db: &Connection,
    sid: &str,
    start: u64,
    end: u64,
    mut visit: impl FnMut(u64, Option<Message>, IdState) -> DbResult<()>,
) -> DbResult<[u8; 32]> {
    ensure(valid_id(sid) && start <= end && i64::try_from(end).is_ok())?;
    let mut hash = Sha256::new()
        .chain_update(b"ref/store/history/v1\0")
        .chain_update((sid.len() as u64).to_le_bytes())
        .chain_update(sid)
        .chain_update(start.to_le_bytes())
        .chain_update(end.to_le_bytes());
    let mut stmt = db.prepare_cached(
        "SELECT seq,id,time,data,layout_meta FROM messages
         WHERE session_id=?1 AND seq>=?2 AND seq<?3 ORDER BY seq",
    )?;
    let mut rows = stmt.query(params![sid, start, end])?;
    let mut next = start;
    let mut ids = HashMap::<String, bool>::new();
    while let Some(row) = rows.next()? {
        let seq: u64 = row.get(0)?;
        let id: String = row.get(1)?;
        ensure(seq == next)?;
        next = next.checked_add(1).ok_or_else(conflict)?;
        hash_columns(&mut hash, row, 5)?;
        let time: Option<i64> = row.get(2)?;
        let data = row.get_ref(3)?.as_str().map_err(|_| conflict())?;
        let layout: Option<String> = row.get(4)?;
        let message = serde_json::from_str::<Message>(data).ok();
        if let Some(m) = &message {
            ensure(id == m.id && time.is_none_or(|t| t == m.time))?;
            let meta: ref_proto::MessageLayoutMeta =
                serde_json::from_str(layout.as_deref().ok_or_else(conflict)?)?;
            let actual = compute_layout_meta(seq, m);
            ensure(
                meta.id == id
                    && meta.seq == seq
                    && meta.role == actual.role
                    && meta.source_kind == actual.source_kind,
            )?;
        }
        // Even an unreadable row owns its column ID. Neither a gap nor an
        // invalid ID clears the seen set for later records in the segment.
        let state = if !valid_id(&id) {
            IdState::Invalid
        } else if let Some(unreadable) = ids.get_mut(&id) {
            *unreadable |= message.is_none();
            IdState::Repeat {
                unreadable: *unreadable,
            }
        } else {
            ids.insert(id, message.is_none());
            IdState::First
        };
        visit(seq, message, state)?;
    }
    ensure(next == end)?;
    Ok(hash.finalize().into())
}

fn load_messages_range_strict(
    db: &Connection,
    sid: &str,
    start: u64,
    end: u64,
) -> DbResult<StrictRange> {
    read_window(db, sid, start, end, true)
}

fn read_window(
    db: &Connection,
    sid: &str,
    start: u64,
    end: u64,
    for_undo: bool,
) -> DbResult<StrictRange> {
    let mut first_summary = None;
    let mut writable_start = start;
    let mut messages = Vec::new();
    let seal = walk_rows(db, sid, start, end, |seq, m, state| {
        if seq == start {
            first_summary = m.as_ref().map(|m| {
                m.role == ref_proto::Role::User
                    && matches!(m.source, ref_proto::MessageSource::Compaction)
            });
        }
        match (m, state) {
            (Some(m), IdState::First) => messages.push(m),
            (_, IdState::Repeat { unreadable: true }) if for_undo => return Err(conflict()),
            _ => {
                writable_start = seq + 1;
                messages.clear();
            }
        }
        Ok(())
    })?;
    if start > 0 && !messages.is_empty() {
        let ids = messages.iter().map(|m| m.id.as_str()).collect();
        let hits = batch_hits(db, sid, start, &ids)?;
        if let Some(last) = messages
            .iter()
            .rposition(|m| hits.get(&m.id) != Some(&Hits::Zero))
        {
            messages.drain(..=last);
            writable_start = end - messages.len() as u64;
        }
    }
    ensure(messages.len() as u64 == end - writable_start)?;
    let dup_anchor = if writable_start > start {
        let anchor =
            load_display_range(db, sid, writable_start - 1, writable_start, writable_start)?
                .pop()
                .ok_or_else(conflict)?;
        ensure(!valid_id(&anchor.id))?;
        // Both clear and drain retain the scanned prefix's slots. Trim only
        // once, after the final writable suffix and its anchor are known.
        let k = messages.len();
        if k == 0 {
            messages = Vec::new();
        } else if messages.capacity() > k.saturating_mul(2) {
            messages = messages.into_boxed_slice().into_vec();
        }
        Some(anchor)
    } else {
        None
    };
    Ok(StrictRange {
        writable_start,
        messages,
        seal,
        first_summary,
        dup_anchor,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum AnchorKind {
    Gap,
    Duplicate,
}

type DisplayNames = HashMap<(AnchorKind, u64), String>;

fn display_alias(
    root: String,
    mut occupied: impl FnMut(&str) -> DbResult<bool>,
) -> DbResult<String> {
    if !occupied(&root)? {
        return Ok(root);
    }
    let mut suffix = 1u64;
    loop {
        let candidate = format!("{root}@{suffix}");
        if !occupied(&candidate)? {
            return Ok(candidate);
        }
        suffix = suffix.checked_add(1).ok_or_else(conflict)?;
    }
}

fn duplicate_display(alias: String, m: &Message) -> Message {
    use ref_proto::{MessageSource, Part, Role};
    let role = match m.role {
        Role::User => "用户",
        Role::Assistant => "助手",
    };
    let source = match &m.source {
        MessageSource::Human => "人工输入",
        MessageSource::Peer { .. } => "会话消息",
        MessageSource::Spawn { .. } => "创建提示",
        MessageSource::Reminder => "提醒",
        MessageSource::Compaction => "摘要",
        MessageSource::Shell => "命令",
        MessageSource::Instructions { .. } => "指令",
    };
    let mut parts = vec![Part::Text {
        text: format!("消息标识冲突，仅显示文字（原角色：{role}，来源：{source}）。"),
        time: m.time,
    }];
    let placeholder = || Part::Text {
        text: "[图片已隔离]".into(),
        time: m.time,
    };
    if let Some(goal) = &m.goal_context {
        parts.push(Part::Text {
            text: goal.text.clone(),
            time: m.time,
        });
        parts.extend(goal.images.iter().map(|_| placeholder()));
    }
    for part in &m.parts {
        match part {
            Part::Text { .. } => parts.push(part.clone()),
            Part::Image { .. } => parts.push(placeholder()),
            Part::Tool {
                output,
                images,
                time,
                ..
            } => {
                if let Some(text) = output {
                    parts.push(Part::Text {
                        text: text.clone(),
                        time: *time,
                    });
                }
                parts.extend(images.iter().map(|_| placeholder()));
            }
            Part::Reasoning { .. } => {}
        }
    }
    Message {
        id: alias,
        role: Role::User,
        source: MessageSource::Reminder,
        time: m.time,
        time_end: None,
        parts,
        model: None,
        agent: None,
        usage: None,
        error: None,
        goal_context: None,
    }
}

fn display_message(
    seq: u64,
    id: &str,
    data: &str,
    hits: Hits,
    aliases: &DisplayNames,
) -> DbResult<Message> {
    ensure(hits == Hits::Many || hits == Hits::One(seq))?;
    let alias = |kind| aliases.get(&(kind, seq)).cloned().ok_or_else(conflict);
    let Ok(mut m) = serde_json::from_str::<Message>(data) else {
        let mut gap = crate::session::history_gap(seq);
        gap.id = alias(AnchorKind::Gap)?;
        return Ok(gap);
    };
    ensure(id == m.id)?;
    if hits == Hits::Many || !valid_id(id) {
        return Ok(duplicate_display(alias(AnchorKind::Duplicate)?, &m));
    }
    m.strip_image_data();
    Ok(m)
}

const PAGE_RANGE: &str = "SELECT seq,id FROM messages
    WHERE session_id=?1 AND seq>=?2 AND seq<?3 ORDER BY seq";
const PAGE_BEFORE: &str = "SELECT seq,id FROM messages
    WHERE session_id=?1 AND seq<?2 ORDER BY seq DESC LIMIT ?3";

fn load_display_range(
    db: &Connection,
    sid: &str,
    start: u64,
    end: u64,
    window: u64,
) -> DbResult<Vec<Message>> {
    display_page(db, sid, start, end, window, None)
}

// None means a forward range (byte budget applied by the merged memory/disk
// pager). Backward pages spend their budget on projected rows, newest first.
fn display_page(
    db: &Connection,
    sid: &str,
    start: u64,
    end: u64,
    window: u64,
    backwards: Option<usize>,
) -> DbResult<Vec<Message>> {
    ensure(valid_id(sid) && start <= end && end <= window && i64::try_from(window).is_ok())?;
    ensure(end - start <= ref_proto::PAGE_MAX as u64)?;
    let mut keys = Vec::new();
    let mut stmt = db.prepare_cached(if backwards.is_some() {
        PAGE_BEFORE
    } else {
        PAGE_RANGE
    })?;
    let mut rows = if backwards.is_some() {
        stmt.query(params![sid, end, end - start])?
    } else {
        stmt.query(params![sid, start, end])?
    };
    while let Some(row) = rows.next()? {
        let seq: u64 = row.get(0)?;
        let offset = keys.len() as u64;
        ensure(offset < end - start)?;
        ensure(
            seq == if backwards.is_some() {
                end - 1 - offset
            } else {
                start + offset
            },
        )?;
        keys.push((seq, row.get::<_, String>(1)?));
    }
    ensure(keys.len() as u64 == end - start)?;
    let ids = keys.iter().map(|(_, id)| id.as_str()).collect();
    let seqs: Vec<_> = keys.iter().map(|(seq, _)| *seq).collect();
    let (hits, aliases) = display_names(db, sid, window, &ids, &seqs)?;
    let mut data = db.prepare_cached(BOUND_ROW)?;
    let mut messages = Vec::new();
    let mut bytes = 0usize;
    for (seq, id) in keys {
        let hit = *hits.get(&id).ok_or_else(conflict)?;
        let mut rows = data.query(params![sid, seq])?;
        let row = rows.next()?.ok_or_else(conflict)?;
        ensure(row.get_ref(0)?.as_str().map_err(|_| conflict())? == id)?;
        let raw = row.get_ref(1)?.as_str().map_err(|_| conflict())?;
        let m = display_message(seq, &id, raw, hit, &aliases)?;
        if let Some(max) = backwards {
            bytes = bytes
                .checked_add(serde_json::to_string(&m)?.len())
                .ok_or_else(conflict)?;
            if !messages.is_empty() && bytes > max {
                break;
            }
        }
        messages.push(m);
        if backwards.is_some_and(|max| bytes >= max) {
            break;
        }
    }
    if backwards.is_some() {
        messages.reverse();
    }
    Ok(messages)
}

fn text_projection(m: &mut Message) -> DbResult<bool> {
    ensure(valid_id(&m.id))?;
    if m.role != ref_proto::Role::User || !matches!(m.source, ref_proto::MessageSource::Human) {
        return Ok(false);
    }
    let mut frozen = false;
    for p in &mut m.parts {
        if let ref_proto::Part::Image { image, .. } = p
            && image.data.is_empty()
        {
            frozen = true;
            image.id = None;
            image.size = None;
        }
    }
    Ok(frozen)
}

fn project(messages: &mut [Message], text_only: bool) -> DbResult<()> {
    if text_only {
        for m in messages {
            text_projection(m)?;
        }
    }
    Ok(())
}

fn physical_end(db: &Connection, sid: &str) -> DbResult<u64> {
    let (start, last): (Option<u64>, Option<u64>) = db.query_row(
        "SELECT min(seq),max(seq) FROM messages WHERE session_id=?1",
        [sid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure(start.is_none_or(|v| v == 0))?;
    Ok(last.map_or(0, |seq| seq + 1))
}

fn text_stamp(db: &Connection, sid: &str) -> DbResult<(TextStamp, u64)> {
    text_stamp_with(db, sid, |_, _| Ok(()))
}

fn text_stamp_with(
    db: &Connection,
    sid: &str,
    mut visit: impl FnMut(u64, Option<&Message>) -> DbResult<()>,
) -> DbResult<(TextStamp, u64)> {
    let store: String = db.query_row(
        "SELECT id FROM attachment_store WHERE singleton=1 AND bound IN (0,1)
         AND (SELECT count(*) FROM attachment_store)=1",
        [],
        |r| r.get(0),
    )?;
    ensure(
        store.len() == 32
            && store
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
    )?;
    let mut hash = Sha256::new()
        .chain_update(b"ref/store/text/v1\0")
        .chain_update(&store);
    let mut stmt = db.prepare_cached(
        "SELECT id,info,cwd,title,name,created_at,updated_at,extra,parent,pinned_at,closed_at
         FROM sessions WHERE id=?1",
    )?;
    let mut rows = stmt.query([sid])?;
    let row = rows.next()?.ok_or_else(conflict)?;
    let info: SessionInfo =
        serde_json::from_str(row.get_ref(1)?.as_str().map_err(|_| conflict())?)?;
    ensure(info.id == sid)?;
    hash_columns(&mut hash, row, 11)?;
    let end = physical_end(db, sid)?;
    let mut floor = 0;
    let mut id_floor = 0;
    hash.update(walk_rows(db, sid, 0, end, |seq, m, state| {
        let conflict_id = !matches!(state, IdState::First);
        if conflict_id {
            id_floor = seq + 1;
        }
        if conflict_id || m.as_ref().is_none_or(|m| !attachments::valid_import(m)) {
            floor = seq + 1;
        }
        visit(seq, m.as_ref())
    })?);
    Ok((
        TextStamp {
            sid: sid.into(),
            store,
            end,
            id_floor,
            seal: hash.finalize().into(),
        },
        floor,
    ))
}

// Keep the tolerant parent and message reads on one snapshot. Publish the
// pre-projection message hashes only after projection and commit both succeed.
fn load_plain(
    db: &Connection,
    cache: &mut HashMap<String, Cached>,
    id: &str,
    text_only: bool,
) -> DbResult<Persisted> {
    cache.remove(id);
    let mut candidate = HashMap::new();
    let tx = db.unchecked_transaction().map_err(|_| conflict())?;
    let (mut p, _) = load_from(&tx, &mut candidate, id, false)?;
    project(&mut p.messages, text_only)?;
    tx.commit().map_err(|_| conflict())?;
    cache.extend(candidate);
    Ok(p)
}

fn load_for_live(
    db: &Connection,
    cache: &mut HashMap<String, Cached>,
    id: &str,
    text_only: bool,
) -> DbResult<LiveLoad> {
    cache.remove(id);
    let tx = db.unchecked_transaction()?;
    let mut candidate = HashMap::new();
    let (mut p, dup_anchor) = load_from(&tx, &mut candidate, id, true)?;
    let frozen = frozen_ids(&tx, id, p.window_start_seq)?;
    let base = if text_only {
        let (stamp, floor) = text_stamp(&tx, id)?;
        ensure(stamp.id_floor == frozen.end)?;
        project(&mut p.messages, true)?;
        TextBase::new(floor, TextState::Loaded(stamp), frozen)
    } else {
        let stamp = shared_stamp(&tx, id)?;
        ensure(stamp.id_floor == frozen.end)?;
        TextBase::new(
            0,
            TextState::Shared {
                window: p.window_start_seq,
                stamp,
            },
            frozen,
        )
    };
    tx.commit()?;
    if !text_only {
        cache.extend(candidate);
    }
    Ok(LiveLoad {
        p,
        base,
        dup_anchor,
    })
}

fn load_from(
    db: &Connection,
    cache: &mut HashMap<String, Cached>,
    id: &str,
    active_only: bool,
) -> DbResult<(Persisted, Option<Message>)> {
    let row: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT info, extra FROM sessions WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((info, extra)) = row else {
        return Err(format!("Session not found: {id}").into());
    };
    #[cfg(test)]
    if !active_only {
        tests::pause_after_probe(id);
    }
    let info: SessionInfo =
        serde_json::from_str(&info).map_err(|e| format!("Session {id} is corrupt: {e}"))?;
    let extra: Extra = match extra.map(|x| serde_json::from_str(&x)) {
        None => Extra::default(),
        Some(Ok(e)) => e,
        Some(Err(e)) => {
            tracing::warn!(session = %id, "corrupt extra, using defaults: {e}");
            Extra::default()
        }
    };
    let (window_start_seq, messages, contiguous, dup_anchor) = if active_only {
        ensure(info.id == id)?;
        let epoch = latest_compaction_seq(db, id)?;
        let end = physical_end(db, id)?;
        let range = read_window(db, id, epoch, end, false)?;
        ensure(epoch == 0 || range.first_summary != Some(false))?;
        (range.writable_start, range.messages, true, range.dup_anchor)
    } else {
        let mut stmt =
            db.prepare_cached("SELECT seq, data FROM messages WHERE session_id = ?1 ORDER BY seq")?;
        let mut rows = stmt.query([id])?;
        let mut messages = Vec::new();
        let mut contiguous = true;
        while let Some(row) = rows.next()? {
            contiguous &= row.get::<_, i64>(0)? == messages.len() as i64;
            match serde_json::from_str::<Message>(&row.get::<_, String>(1)?) {
                Ok(m) => messages.push(m),
                Err(_) => contiguous = false,
            }
        }
        (0, messages, contiguous, None)
    };
    let p = Persisted {
        info,
        messages,
        reported: extra.reported,
        context_notice: extra.context_notice,
        model_explicit: extra.model_explicit,
        window_start_seq,
        force_persist: false,
    };
    if contiguous {
        let e = Extra {
            reported: p.reported,
            context_notice: p.context_notice,
            model_explicit: p.model_explicit,
        };
        cache.insert(
            id.to_string(),
            Cached {
                info: hash_json(&(&p.info, &e)),
                window_start_seq,
                msgs: p.messages.iter().map(hash_json).collect(),
            },
        );
    } else {
        // A tolerant read cannot establish a writable physical window.
        cache.remove(id);
    }
    Ok((p, dup_anchor))
}

fn latest_compaction_seq(db: &Connection, id: &str) -> DbResult<u64> {
    let seq: Option<i64> = db
        .query_row(
            "SELECT seq FROM messages
             WHERE session_id = ?1
               AND CASE WHEN json_valid(layout_meta)
                        THEN json_extract(layout_meta, '$.source_kind')
                   END = 'compaction'
             ORDER BY seq DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(seq.unwrap_or(0).max(0) as u64)
}

// Only the command boundary starts a transaction. The same probes also run inside
// live installation and IMMEDIATE saves; they must use their caller's snapshot.
fn read_snapshot<T>(db: &Connection, read: impl FnOnce(&Connection) -> DbResult<T>) -> DbResult<T> {
    let tx = db.unchecked_transaction().map_err(|_| conflict())?;
    let value = read(&tx).map_err(|_| conflict())?;
    tx.commit().map_err(|_| conflict())?;
    Ok(value)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hits {
    Zero,
    One(u64),
    Many,
}

impl Hits {
    fn record(&mut self, seq: u64) {
        *self = match *self {
            Self::Zero => Self::One(seq),
            _ => Self::Many,
        };
    }
}

const HIT_ALL: &str = "SELECT seq FROM messages INDEXED BY messages_id
    WHERE session_id=?1 AND id=?2 LIMIT 2";
const HIT_PREFIX: &str = "SELECT seq FROM messages INDEXED BY messages_id
    WHERE session_id=?1 AND id=?2 AND seq<?3 LIMIT 2";
const BOUND_ROW: &str = "SELECT id,data FROM messages WHERE session_id=?1 AND seq=?2";

// Some upgrades predate this index. Merely finding its name doesn't establish
// that the exact equality probes below can seek on both columns.
fn has_id_index(db: &Connection) -> DbResult<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_index_list('messages')
            WHERE name='messages_id' AND partial=0)
         AND (SELECT count(*) FROM pragma_index_info('messages_id'))=2
         AND (SELECT count(*) FROM pragma_index_xinfo('messages_id') WHERE key=1 AND coll='BINARY'
            AND ((seqno=0 AND name='session_id') OR (seqno=1 AND name='id')))=2",
        [],
        |r| r.get(0),
    )?)
}

fn probe(
    stmt: &mut rusqlite::Statement<'_>,
    sid: &str,
    mid: &str,
    upper: Option<u64>,
) -> DbResult<Hits> {
    let mut rows = match upper {
        Some(w) => stmt.query(params![sid, mid, w])?,
        None => stmt.query(params![sid, mid])?,
    };
    let mut hits = Hits::Zero;
    while let Some(row) = rows.next()? {
        let seq: u64 = row.get(0)?;
        ensure(upper.is_none_or(|w| seq < w))?;
        hits.record(seq);
    }
    Ok(hits)
}

fn id_hits(db: &Connection, sid: &str, mid: &str, upper: Option<u64>) -> DbResult<Hits> {
    if upper == Some(0) {
        return Ok(Hits::Zero);
    }
    let sql = match (has_id_index(db)?, upper) {
        (true, None) => HIT_ALL,
        (true, Some(_)) => HIT_PREFIX,
        (false, None) => "SELECT seq FROM messages WHERE session_id=?1 AND id=?2 LIMIT 2",
        (false, Some(_)) => {
            "SELECT seq FROM messages WHERE session_id=?1 AND id=?2 AND seq<?3 LIMIT 2"
        }
    };
    let mut stmt = db.prepare_cached(sql)?;
    probe(&mut stmt, sid, mid, upper)
}

fn message_seq(db: &Connection, sid: &str, mid: &str, upper: Option<u64>) -> DbResult<Option<u64>> {
    ensure(valid_id(sid) && valid_id(mid))?;
    match id_hits(db, sid, mid, upper)? {
        Hits::Zero => Ok(None),
        Hits::One(seq) => Ok(Some(seq)),
        Hits::Many => Err(conflict()),
    }
}

fn load_message(
    db: &Connection,
    sid: &str,
    mid: &str,
    upper: Option<u64>,
) -> DbResult<Option<(u64, Message)>> {
    let Some(seq) = message_seq(db, sid, mid, upper)? else {
        return Ok(None);
    };
    let (id, data): (String, String) = db
        .prepare_cached(BOUND_ROW)?
        .query_row(params![sid, seq], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let m: Message = serde_json::from_str(&data).map_err(|_| conflict())?;
    ensure(id == mid && m.id == id)?;
    Ok(Some((seq, m)))
}

fn scan_keys(
    db: &Connection,
    sid: &str,
    upper: u64,
    mut visit: impl FnMut(&str, u64) -> DbResult<()>,
) -> DbResult<()> {
    let mut stmt = db.prepare_cached(
        "SELECT id,seq FROM messages WHERE session_id=?1 AND seq<?2 ORDER BY seq",
    )?;
    let mut rows = stmt.query(params![sid, upper])?;
    while let Some(row) = rows.next()? {
        let seq: u64 = row.get(1)?;
        ensure(seq < upper)?;
        visit(row.get_ref(0)?.as_str().map_err(|_| conflict())?, seq)?;
    }
    Ok(())
}

fn batch_hits(
    db: &Connection,
    sid: &str,
    upper: u64,
    ids: &HashSet<&str>,
) -> DbResult<HashMap<String, Hits>> {
    Ok(display_names(db, sid, upper, ids, &[])?.0)
}

// One batch proves both physical counts and the reservation of display-only
// names. Without a suitable index, share a single key scan across both tasks.
fn display_names(
    db: &Connection,
    sid: &str,
    upper: u64,
    ids: &HashSet<&str>,
    seqs: &[u64],
) -> DbResult<(HashMap<String, Hits>, DisplayNames)> {
    let mut hits: HashMap<_, _> = ids.iter().map(|&id| (id.to_owned(), Hits::Zero)).collect();
    let mut aliases = DisplayNames::new();
    if upper == 0 || ids.is_empty() {
        return Ok((hits, aliases));
    }
    let mut roots = HashMap::new();
    for &seq in seqs {
        roots.insert(format!("history-dup@{seq}"), (AnchorKind::Duplicate, seq));
        roots.insert(format!("history-gap@{seq}"), (AnchorKind::Gap, seq));
    }
    if has_id_index(db)? {
        let mut stmt = db.prepare_cached(HIT_PREFIX)?;
        for (id, value) in &mut hits {
            *value = probe(&mut stmt, sid, id, Some(upper))?;
            #[cfg(test)]
            tests::pause_after_probe(sid);
        }
        for (root, key) in roots {
            aliases.insert(
                key,
                display_alias(root, |id| {
                    Ok(probe(&mut stmt, sid, id, Some(upper))? != Hits::Zero)
                })?,
            );
        }
    } else {
        let mut occupied = HashSet::new();
        scan_keys(db, sid, upper, |id, seq| {
            if let Some(value) = hits.get_mut(id) {
                value.record(seq);
            }
            if roots.contains_key(id)
                || id.rsplit_once('@').is_some_and(|(root, n)| {
                    roots.contains_key(root)
                        && n.parse::<u64>().is_ok_and(|i| i > 0 && n == i.to_string())
                })
            {
                occupied.insert(id.to_owned());
            }
            Ok(())
        })?;
        for (root, key) in roots {
            aliases.insert(key, display_alias(root, |id| Ok(occupied.contains(id)))?);
        }
    }
    Ok((hits, aliases))
}

fn prefix_ids<'a>(sid: &str, window: u64, ids: &'a [String]) -> DbResult<HashSet<&'a str>> {
    let mut keys = HashSet::new();
    ensure(
        valid_id(sid)
            && i64::try_from(window).is_ok()
            && ids
                .iter()
                .all(|id| valid_id(id) && keys.insert(id.as_str())),
    )?;
    Ok(keys)
}

fn check_prefix(db: &Connection, sid: &str, window: u64, ids: &[String]) -> DbResult<()> {
    let keys = prefix_ids(sid, window, ids)?;
    if window == 0 || keys.is_empty() {
        return Ok(());
    }
    let hits = batch_hits(db, sid, window, &keys)?;
    ensure(hits.values().all(|&hit| hit == Hits::Zero))
}

fn load_messages_range(
    db: &Connection,
    session_id: &str,
    start_seq: u64,
    end_seq: u64,
) -> DbResult<Vec<Message>> {
    let mut stmt = db.prepare_cached(
        "SELECT seq, data FROM messages
         WHERE session_id = ?1 AND seq >= ?2 AND seq < ?3
         ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![session_id, start_seq as i64, end_seq as i64], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (seq, data) = r?;
        match serde_json::from_str::<Message>(&data) {
            Ok(m) => out.push(m),
            Err(e) => tracing::warn!(session = %session_id, seq, "skipping corrupt message: {e}"),
        }
    }
    Ok(out)
}

fn load_messages_before(
    db: &Connection,
    session_id: &str,
    before_seq: u64,
    limit: usize,
    max_bytes: usize,
    window: u64,
) -> DbResult<(Vec<Message>, u64, u64)> {
    let start = before_seq.saturating_sub(limit as u64);
    let msgs = display_page(db, session_id, start, before_seq, window, Some(max_bytes))?;
    let first = before_seq - msgs.len() as u64;
    Ok((msgs, first, before_seq))
}

fn last_human_seq_before(
    db: &Connection,
    session_id: &str,
    before_seq: u64,
) -> DbResult<Option<u64>> {
    let seq: Option<i64> = db
        .query_row(
            "SELECT seq FROM messages
             WHERE session_id = ?1 AND seq < ?2
               AND CASE WHEN json_valid(layout_meta)
                        THEN json_extract(layout_meta, '$.role')
                   END = 'user'
               AND CASE WHEN json_valid(layout_meta)
                        THEN json_extract(layout_meta, '$.source_kind')
                   END = 'human'
             ORDER BY seq DESC LIMIT 1",
            params![session_id, before_seq as i64],
            |r| r.get(0),
        )
        .optional()?;
    Ok(seq.map(|s| s.max(0) as u64))
}

fn compaction_seq_before(db: &Connection, session_id: &str, before_seq: u64) -> DbResult<u64> {
    let seq: Option<i64> = db
        .query_row(
            "SELECT seq FROM messages
             WHERE session_id = ?1 AND seq < ?2
               AND CASE WHEN json_valid(layout_meta)
                        THEN json_extract(layout_meta, '$.source_kind')
                   END = 'compaction'
             ORDER BY seq DESC LIMIT 1",
            params![session_id, before_seq as i64],
            |r| r.get(0),
        )
        .optional()?;
    Ok(seq.unwrap_or(0).max(0) as u64)
}

fn resolve_id(db: &Connection, q: &str) -> DbResult<String> {
    let q = q.trim();
    if q.is_empty() {
        return Err("Error: session name or id must not be empty."
            .to_string()
            .into());
    }
    if let Some(id) = db
        .query_row("SELECT id FROM sessions WHERE id = ?1 LIMIT 1", [q], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    {
        return Ok(id);
    }
    let mut stmt = db.prepare_cached(
        "SELECT id, name FROM sessions WHERE name = ?1 COLLATE NOCASE ORDER BY updated_at DESC",
    )?;
    let candidates: Vec<(String, String)> = stmt
        .query_map([q], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let exact: Vec<&(String, String)> = candidates.iter().filter(|(_, n)| n == q).collect();
    match exact.len() {
        1 => return Ok(exact[0].0.clone()),
        n if n > 1 => {
            let c: Vec<String> = exact
                .iter()
                .map(|(id, name)| format!("\"{name}\" (id {id})"))
                .collect();
            return Err(format!(
                "Error: \"{q}\" matches multiple history sessions. Candidates: {}. Use the id.",
                c.join(", ")
            )
            .into());
        }
        _ => {}
    }
    match candidates.len() {
        1 => Ok(candidates[0].0.clone()),
        0 => Err(format!("Error: no live or history session matching \"{q}\".").into()),
        _ => {
            let c: Vec<String> = candidates
                .iter()
                .map(|(id, name)| format!("\"{name}\" (id {id})"))
                .collect();
            Err(format!(
                "Error: \"{q}\" is ambiguous in history. Candidates: {}. Use the id.",
                c.join(", ")
            )
            .into())
        }
    }
}

fn ids_by_name(db: &Connection, name: &str) -> DbResult<Vec<String>> {
    let mut stmt = db.prepare_cached("SELECT id FROM sessions WHERE name = ?1 COLLATE NOCASE")?;
    let rows = stmt.query_map([name], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn resolve_sessions(
    db: &Connection,
    queries: &[String],
    exclude_live_ids: &HashSet<String>,
) -> DbResult<HashMap<String, Option<String>>> {
    let mut by_id = db.prepare_cached("SELECT id FROM sessions WHERE id = ?1 LIMIT 1")?;
    let mut by_name =
        db.prepare_cached("SELECT id, name FROM sessions WHERE name = ?1 COLLATE NOCASE")?;
    let mut out = HashMap::with_capacity(queries.len());
    for q in queries {
        if q.is_empty() {
            out.insert(q.clone(), None);
            continue;
        }
        if let Some(id) = by_id.query_row([q], |r| r.get::<_, String>(0)).optional()? {
            out.insert(q.clone(), Some(id));
            continue;
        }
        let mut exact_match: Option<String> = None;
        let mut ambiguous = false;
        let mut rows = by_name.query([q])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let name: String = row.get(1)?;
            if name == *q && !exclude_live_ids.contains(&id) {
                if exact_match.is_some() {
                    ambiguous = true;
                    break;
                }
                exact_match = Some(id);
            }
        }
        out.insert(q.clone(), if ambiguous { None } else { exact_match });
    }
    Ok(out)
}

fn fts_phrase(q: &str) -> String {
    format!("\"{}\"", q.replace('"', "\"\""))
}

fn build_session_where(
    cwd: Option<&str>,
    creator: Option<&str>,
    extra_creator_ids: &[String],
    query: Option<&str>,
    exclude_ids: &[String],
) -> (String, Vec<SqlValue>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();

    if let Some(c) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("s.cwd = ?".into());
        params.push(SqlValue::Text(c.to_string()));
    }

    if let Some(cr) = creator.map(str::trim).filter(|s| !s.is_empty()) {
        if cr == "user" {
            clauses.push("(s.parent IS NULL OR s.parent = '')".into());
        } else if extra_creator_ids.is_empty() {
            clauses.push(
                "(s.parent = ? OR s.parent IN (SELECT id FROM sessions WHERE name = ? COLLATE NOCASE))"
                    .into(),
            );
            params.push(SqlValue::Text(cr.to_string()));
            params.push(SqlValue::Text(cr.to_string()));
        } else {
            let placeholders = vec!["?"; extra_creator_ids.len()].join(",");
            clauses.push(format!(
                "(s.parent = ? OR s.parent IN ({placeholders}) OR s.parent IN (SELECT id FROM sessions WHERE name = ? COLLATE NOCASE))"
            ));
            params.push(SqlValue::Text(cr.to_string()));
            for id in extra_creator_ids {
                params.push(SqlValue::Text(id.clone()));
            }
            params.push(SqlValue::Text(cr.to_string()));
        }
    }

    if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
        if q.chars().count() >= FTS_TRIGRAM_MIN_CHARS {
            let phrase = fts_phrase(q);
            let parent_phrase = format!("{{title name}} : {phrase}");
            clauses.push(
                "(s.id IN (SELECT id FROM sessions_fts WHERE sessions_fts MATCH ?) \
                 OR s.parent IN (SELECT id FROM sessions_fts WHERE sessions_fts MATCH ?))"
                    .into(),
            );
            params.push(SqlValue::Text(phrase));
            params.push(SqlValue::Text(parent_phrase));
        } else {
            let ql = q.to_lowercase();
            clauses.push(
                "(INSTR(LOWER(COALESCE(s.title, '')), ?) > 0 \
                 OR INSTR(LOWER(COALESCE(s.name, '')), ?) > 0 \
                 OR INSTR(LOWER(COALESCE(s.cwd, '')), ?) > 0 \
                 OR INSTR(LOWER(COALESCE(s.id, '')), ?) > 0 \
                 OR INSTR(LOWER(COALESCE(s.parent, '')), ?) > 0 \
                 OR s.parent IN (SELECT id FROM sessions WHERE INSTR(LOWER(COALESCE(name, '')), ?) > 0 OR INSTR(LOWER(COALESCE(title, '')), ?) > 0))"
                    .into(),
            );
            for _ in 0..7 {
                params.push(SqlValue::Text(ql.clone()));
            }
        }
    }

    if !exclude_ids.is_empty() {
        let placeholders = vec!["?"; exclude_ids.len()].join(",");
        clauses.push(format!("s.id NOT IN ({placeholders})"));
        for id in exclude_ids {
            params.push(SqlValue::Text(id.clone()));
        }
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    (where_sql, params)
}

fn count_present(db: &Connection, ids: &[String]) -> DbResult<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let mut unique = Vec::with_capacity(ids.len());
    let mut seen = HashSet::with_capacity(ids.len());
    for id in ids {
        if seen.insert(id.as_str()) {
            unique.push(id.as_str());
        }
    }
    let mut count = 0usize;
    for chunk in unique.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!("SELECT COUNT(*) FROM sessions WHERE id IN ({placeholders})");
        let params: Vec<SqlValue> = chunk
            .iter()
            .map(|id| SqlValue::Text((*id).to_string()))
            .collect();
        let n: i64 = db.query_row(&sql, params_from_iter(params), |r| r.get(0))?;
        count += n.max(0) as usize;
    }
    Ok(count)
}

fn total_history(
    db: &Connection,
    total_sessions: usize,
    exclude_ids: &[String],
) -> DbResult<usize> {
    Ok(total_sessions.saturating_sub(count_present(db, exclude_ids)?))
}

fn count_excluding(
    db: &Connection,
    total_sessions: usize,
    creator: Option<&str>,
    creator_ids: &[String],
    exclude_ids: &[String],
) -> DbResult<usize> {
    if creator.is_none() {
        return total_history(db, total_sessions, exclude_ids);
    }
    let (where_sql, params) = build_session_where(None, creator, creator_ids, None, exclude_ids);
    let sql = format!("SELECT COUNT(*) FROM sessions s {where_sql}");
    let n: i64 = db.query_row(&sql, params_from_iter(params), |r| r.get(0))?;
    Ok(n.max(0) as usize)
}

fn read_session_infos(
    db: &Connection,
    sql: &str,
    params: Vec<SqlValue>,
) -> DbResult<Vec<SessionInfo>> {
    let mut stmt = db.prepare(sql)?;
    let rows = stmt.query_map(params_from_iter(params), |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for r in rows {
        let raw = r?;
        match serde_json::from_str::<SessionInfo>(&raw) {
            Ok(i) => out.push(i),
            Err(e) => tracing::warn!("skipping corrupt session row: {e}"),
        }
    }
    Ok(out)
}

fn query_page(
    db: &Connection,
    where_sql: &str,
    mut params: Vec<SqlValue>,
    total: usize,
    limit: usize,
    offset: usize,
) -> DbResult<Vec<SessionInfo>> {
    if limit == 0 || offset >= total {
        return Ok(Vec::new());
    }
    if offset > total / 2 {
        let take = limit.min(total - offset);
        let rev_offset = total - (offset + take);
        let sql = format!(
            "SELECT s.info FROM sessions s {where_sql} \
             ORDER BY s.pinned_at ASC, COALESCE(s.closed_at, s.updated_at) ASC, s.id ASC \
             LIMIT ? OFFSET ?"
        );
        params.push(SqlValue::Integer(take as i64));
        params.push(SqlValue::Integer(rev_offset as i64));
        let mut rows = read_session_infos(db, &sql, params)?;
        rows.reverse();
        return Ok(rows);
    }
    let sql = format!(
        "SELECT s.info FROM sessions s {where_sql} \
         ORDER BY s.pinned_at DESC, COALESCE(s.closed_at, s.updated_at) DESC, s.id DESC \
         LIMIT ? OFFSET ?"
    );
    params.push(SqlValue::Integer(limit as i64));
    params.push(SqlValue::Integer(offset as i64));
    read_session_infos(db, &sql, params)
}

fn page_excluding(
    db: &Connection,
    total_sessions: usize,
    creator: Option<&str>,
    creator_ids: &[String],
    exclude_ids: &[String],
    limit: usize,
    offset: usize,
) -> DbResult<Vec<SessionInfo>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let total = count_excluding(db, total_sessions, creator, creator_ids, exclude_ids)?;
    let (where_sql, params) = build_session_where(None, creator, creator_ids, None, exclude_ids);
    query_page(db, &where_sql, params, total, limit, offset)
}

fn page_for_excluding(
    db: &Connection,
    total_sessions: usize,
    filter: &SessionQuery,
    limit: usize,
    offset: usize,
) -> DbResult<(Vec<SessionInfo>, usize)> {
    let has_filters = filter.cwd.is_some() || filter.creator.is_some() || filter.query.is_some();
    let (where_sql, params) = build_session_where(
        filter.cwd.as_deref(),
        filter.creator.as_deref(),
        &filter.extra_creator_ids,
        filter.query.as_deref(),
        &filter.exclude_ids,
    );
    let total = if has_filters {
        let count_sql = format!("SELECT COUNT(*) FROM sessions s {where_sql}");
        let n: i64 = db.query_row(&count_sql, params_from_iter(params.clone()), |r| r.get(0))?;
        n.max(0) as usize
    } else {
        total_history(db, total_sessions, &filter.exclude_ids)?
    };
    let rows = query_page(db, &where_sql, params, total, limit, offset)?;
    Ok((rows, total))
}

fn list(
    db: &Connection,
    cwd: Option<&str>,
    creator: Option<&str>,
    extra_creator_ids: &[String],
    query: Option<&str>,
    limit: Option<usize>,
    exclude_ids: &[String],
) -> DbResult<Vec<SessionInfo>> {
    let (where_sql, mut params) =
        build_session_where(cwd, creator, extra_creator_ids, query, exclude_ids);
    let limit = limit.map(|l| l as i64).unwrap_or(NO_LIMIT);
    let sql = format!(
        "SELECT s.info FROM sessions s {where_sql} ORDER BY s.pinned_at DESC, COALESCE(s.closed_at, s.updated_at) DESC, s.id DESC LIMIT ?"
    );
    params.push(SqlValue::Integer(limit));
    read_session_infos(db, &sql, params)
}

fn infos(db: &Connection, ids: &[String]) -> DbResult<Vec<SessionInfo>> {
    let mut stmt = db.prepare_cached("SELECT info FROM sessions WHERE id = ?1")?;
    let mut out = Vec::new();
    for id in ids {
        let Some(raw) = stmt.query_row([id], |r| r.get::<_, String>(0)).optional()? else {
            continue;
        };
        match serde_json::from_str::<SessionInfo>(&raw) {
            Ok(i) => out.push(i),
            Err(e) => tracing::warn!(session = %id, "skipping corrupt session row: {e}"),
        }
    }
    Ok(out)
}

fn text_stash(raw: Option<&str>) -> DbResult<()> {
    let Some(raw) = raw else { return Ok(()) };
    ensure(raw.len() <= 128 << 20)?;
    let resume: crate::stash::StashedResume = serde_json::from_str(raw).map_err(|_| conflict())?;
    ensure(resume.pending_queue.iter().all(attachments::valid_import))
}

fn check_stash(db: &Connection, id: &str) -> DbResult<()> {
    let raw: Option<String> = db.query_row(
        "SELECT stashed_resume FROM sessions WHERE id=?1",
        [id],
        |r| r.get(0),
    )?;
    text_stash(raw.as_deref())
}

fn check_text_delete(db: &Connection, id: &str) -> DbResult<()> {
    if !exists(db, id)? {
        return ensure(physical_end(db, id)? == 0);
    }
    ensure(text_stamp(db, id)?.1 == 0)?;
    check_stash(db, id)
}

fn delete(
    db: &mut Connection,
    total_sessions: &mut usize,
    id: &str,
    text_only: bool,
) -> DbResult<bool> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if text_only {
        check_text_delete(&tx, id).map_err(|_| conflict())?;
    }
    let affected_groups: Vec<String> = {
        let mut stmt =
            tx.prepare("SELECT group_id FROM session_group_members WHERE session_id = ?1")?;
        stmt.query_map([id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    tx.execute("DELETE FROM messages WHERE session_id = ?1", [id])?;
    let n = tx.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
    let mut groups_changed = false;
    if !affected_groups.is_empty() {
        groups_changed = true;
        for gid in &affected_groups {
            tx.execute(
                "DELETE FROM session_groups
                 WHERE id = ?1 AND locked = 0
                   AND NOT EXISTS (SELECT 1 FROM session_group_members WHERE group_id = ?1)",
                [gid],
            )?;
        }
    }
    tx.commit()?;
    *total_sessions = total_sessions.saturating_sub(n);
    if n == 0 {
        Err(format!("Session not found: {id}").into())
    } else {
        Ok(groups_changed)
    }
}

fn set_pinned(
    db: &mut Connection,
    id: &str,
    pinned_at: Option<i64>,
) -> DbResult<Option<SessionInfo>> {
    let tx = db.transaction()?;
    let raw: Option<String> = tx
        .query_row("SELECT info FROM sessions WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut info: SessionInfo =
        serde_json::from_str(&raw).map_err(|e| format!("Session {id} is corrupt: {e}"))?;
    info.pinned_at = pinned_at;
    let updated = serde_json::to_string(&info)?;
    tx.execute(
        "UPDATE sessions SET info = ?1, pinned_at = ?2 WHERE id = ?3",
        params![updated, pinned_at, id],
    )?;
    tx.commit()?;
    Ok(Some(info))
}

// ---------------------------------------------------------------------------
// Stash resume & group persistence
// ---------------------------------------------------------------------------

fn set_stashed_resume(
    db: &Connection,
    id: &str,
    resume: Option<&str>,
    text_only: bool,
) -> DbResult<()> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    if text_only {
        check_stash(&tx, id).map_err(|_| conflict())?;
        text_stash(resume)?;
    }
    let n = tx.execute(
        "UPDATE sessions SET stashed_resume = ?1 WHERE id = ?2",
        params![resume, id],
    )?;
    if n == 0 {
        return Err(format!("Session not found: {id}").into());
    }
    tx.commit()?;
    Ok(())
}

fn take_stashed_resume(db: &mut Connection, id: &str, text_only: bool) -> DbResult<Option<String>> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let val: Option<String> = tx
        .query_row(
            "SELECT stashed_resume FROM sessions WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if text_only {
        text_stash(val.as_deref())?;
    }
    if val.is_some() {
        tx.execute(
            "UPDATE sessions SET stashed_resume = NULL WHERE id = ?1",
            [id],
        )?;
    }
    tx.commit()?;
    Ok(val)
}

fn list_groups_raw(db: &Connection) -> DbResult<Vec<RawGroup>> {
    let mut g_stmt = db.prepare_cached(
        "SELECT id, name, locked, created_at, updated_at
         FROM session_groups
         ORDER BY updated_at DESC, created_at DESC, id ASC",
    )?;
    let mut groups: Vec<RawGroup> = g_stmt
        .query_map([], |r| {
            Ok(RawGroup {
                id: r.get(0)?,
                name: r.get(1)?,
                locked: r.get::<_, i64>(2)? != 0,
                created_at: r.get(3)?,
                updated_at: r.get(4)?,
                members: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut m_stmt = db.prepare_cached(
        "SELECT m.group_id, m.session_id, m.position, s.info
         FROM session_group_members m
         JOIN sessions s ON s.id = m.session_id
         ORDER BY m.group_id, m.position ASC",
    )?;
    let mut by_group: HashMap<String, Vec<(String, u32, SessionInfo)>> = HashMap::new();
    let rows = m_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for r in rows {
        let (gid, sid, pos, info_raw) = r?;
        match serde_json::from_str::<SessionInfo>(&info_raw) {
            Ok(info) => {
                by_group
                    .entry(gid)
                    .or_default()
                    .push((sid, pos.max(0) as u32, info));
            }
            Err(e) => tracing::warn!(session = %sid, "skipping corrupt group member info: {e}"),
        }
    }
    for g in &mut groups {
        if let Some(m) = by_group.remove(&g.id) {
            g.members = m;
        }
    }
    Ok(groups)
}

fn group_member_ids(tx: &Connection, group_id: &str) -> DbResult<Vec<String>> {
    let mut stmt = tx.prepare_cached(
        "SELECT session_id FROM session_group_members WHERE group_id = ?1 ORDER BY position ASC",
    )?;
    let rows = stmt.query_map([group_id], |r| r.get::<_, String>(0))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

fn write_group_members(tx: &Connection, group_id: &str, members: &[String]) -> DbResult<()> {
    tx.execute(
        "DELETE FROM session_group_members WHERE group_id = ?1",
        [group_id],
    )?;
    let mut stmt = tx.prepare_cached(
        "INSERT INTO session_group_members (group_id, session_id, position) VALUES (?1, ?2, ?3)",
    )?;
    for (pos, sid) in members.iter().enumerate() {
        stmt.execute(params![group_id, sid, pos as i64])?;
    }
    Ok(())
}

fn ensure_group_exists(tx: &Connection, group_id: &str) -> DbResult<bool> {
    let locked: Option<i64> = tx
        .query_row(
            "SELECT locked FROM session_groups WHERE id = ?1",
            [group_id],
            |r| r.get(0),
        )
        .optional()?;
    match locked {
        Some(v) => Ok(v != 0),
        None => Err(format!("Stash group not found: {group_id}").into()),
    }
}

fn ensure_session_exists(tx: &Connection, session_id: &str) -> DbResult<()> {
    if !exists(tx, session_id)? {
        return Err(format!("Session not found: {session_id}").into());
    }
    Ok(())
}

fn create_group(
    db: &mut Connection,
    id: &str,
    name: &str,
    session_ids: &[String],
) -> DbResult<Vec<RawGroup>> {
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO session_groups (id, name, locked, created_at, updated_at)
         VALUES (?1, ?2, 0, ?3, ?4)",
        params![id, name, now, now],
    )?;
    let mut dedup = Vec::new();
    for sid in session_ids {
        ensure_session_exists(&tx, sid)?;
        if !dedup.contains(sid) {
            dedup.push(sid.clone());
        }
    }
    write_group_members(&tx, id, &dedup)?;
    tx.commit()?;
    list_groups_raw(db)
}

fn rename_group(db: &mut Connection, group_id: &str, name: &str) -> DbResult<Vec<RawGroup>> {
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    let n = tx.execute(
        "UPDATE session_groups SET name = ?1, updated_at = ?2 WHERE id = ?3",
        params![name, now, group_id],
    )?;
    if n == 0 {
        return Err(format!("Stash group not found: {group_id}").into());
    }
    tx.commit()?;
    list_groups_raw(db)
}

fn set_group_locked(db: &mut Connection, group_id: &str, locked: bool) -> DbResult<Vec<RawGroup>> {
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    let n = tx.execute(
        "UPDATE session_groups SET locked = ?1, updated_at = ?2 WHERE id = ?3",
        params![i64::from(locked), now, group_id],
    )?;
    if n == 0 {
        return Err(format!("Stash group not found: {group_id}").into());
    }
    tx.commit()?;
    list_groups_raw(db)
}

fn delete_group(db: &mut Connection, group_id: &str) -> DbResult<Vec<RawGroup>> {
    let tx = db.transaction()?;
    let n = tx.execute("DELETE FROM session_groups WHERE id = ?1", [group_id])?;
    if n == 0 {
        return Err(format!("Stash group not found: {group_id}").into());
    }
    tx.commit()?;
    list_groups_raw(db)
}

fn upsert_member_at(
    tx: &Connection,
    group_id: &str,
    session_id: &str,
    position: Option<u32>,
) -> DbResult<()> {
    let mut members = group_member_ids(tx, group_id)?;
    let existing = members.iter().position(|s| s == session_id);
    if existing.is_some() && position.is_none() {
        return Ok(());
    }
    if let Some(idx) = existing {
        members.remove(idx);
    }
    let idx = position.map_or(members.len(), |p| (p as usize).min(members.len()));
    members.insert(idx, session_id.to_string());
    write_group_members(tx, group_id, &members)
}

fn add_to_group(
    db: &mut Connection,
    group_id: &str,
    session_id: &str,
    position: Option<u32>,
) -> DbResult<Vec<RawGroup>> {
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    ensure_group_exists(&tx, group_id)?;
    ensure_session_exists(&tx, session_id)?;
    upsert_member_at(&tx, group_id, session_id, position)?;
    tx.execute(
        "UPDATE session_groups SET updated_at = ?1 WHERE id = ?2",
        params![now, group_id],
    )?;
    tx.commit()?;
    list_groups_raw(db)
}

fn move_group_member(
    db: &mut Connection,
    from_group_id: Option<&str>,
    to_group_id: &str,
    session_id: &str,
    position: u32,
) -> DbResult<Vec<RawGroup>> {
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    ensure_group_exists(&tx, to_group_id)?;
    ensure_session_exists(&tx, session_id)?;
    if let Some(from_id) = from_group_id
        && from_id != to_group_id
    {
        let locked = ensure_group_exists(&tx, from_id)?;
        let mut from_members = group_member_ids(&tx, from_id)?;
        from_members.retain(|s| s != session_id);
        if from_members.is_empty() && !locked {
            tx.execute("DELETE FROM session_groups WHERE id = ?1", [from_id])?;
        } else {
            write_group_members(&tx, from_id, &from_members)?;
            tx.execute(
                "UPDATE session_groups SET updated_at = ?1 WHERE id = ?2",
                params![now, from_id],
            )?;
        }
    }
    upsert_member_at(&tx, to_group_id, session_id, Some(position))?;
    tx.execute(
        "UPDATE session_groups SET updated_at = ?1 WHERE id = ?2",
        params![now, to_group_id],
    )?;
    tx.commit()?;
    list_groups_raw(db)
}

fn remove_from_group(
    db: &mut Connection,
    group_id: &str,
    session_id: &str,
) -> DbResult<Vec<RawGroup>> {
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    let locked = ensure_group_exists(&tx, group_id)?;
    let mut members = group_member_ids(&tx, group_id)?;
    members.retain(|s| s != session_id);
    if members.is_empty() && !locked {
        tx.execute("DELETE FROM session_groups WHERE id = ?1", [group_id])?;
    } else {
        write_group_members(&tx, group_id, &members)?;
        tx.execute(
            "UPDATE session_groups SET updated_at = ?1 WHERE id = ?2",
            params![now, group_id],
        )?;
    }
    tx.commit()?;
    list_groups_raw(db)
}

fn merge_groups(
    db: &mut Connection,
    source_group_id: &str,
    target_group_id: &str,
) -> DbResult<Vec<RawGroup>> {
    if source_group_id == target_group_id {
        return Err("Cannot merge a group into itself.".to_string().into());
    }
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    ensure_group_exists(&tx, source_group_id)?;
    ensure_group_exists(&tx, target_group_id)?;
    let src_members = group_member_ids(&tx, source_group_id)?;
    let mut dst_members = group_member_ids(&tx, target_group_id)?;
    for sid in src_members {
        if !dst_members.contains(&sid) {
            dst_members.push(sid);
        }
    }
    write_group_members(&tx, target_group_id, &dst_members)?;
    tx.execute(
        "UPDATE session_groups SET updated_at = ?1 WHERE id = ?2",
        params![now, target_group_id],
    )?;
    tx.execute(
        "DELETE FROM session_groups WHERE id = ?1",
        [source_group_id],
    )?;
    tx.commit()?;
    list_groups_raw(db)
}

fn finish_restore_group(
    db: &mut Connection,
    group_id: &str,
    consumed: &HashSet<String>,
) -> DbResult<Vec<RawGroup>> {
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    let locked = ensure_group_exists(&tx, group_id)?;
    if !locked {
        let mut members = group_member_ids(&tx, group_id)?;
        members.retain(|sid| !consumed.contains(sid));
        if members.is_empty() {
            tx.execute("DELETE FROM session_groups WHERE id = ?1", [group_id])?;
        } else if !consumed.is_empty() {
            write_group_members(&tx, group_id, &members)?;
            tx.execute(
                "UPDATE session_groups SET updated_at = ?1 WHERE id = ?2",
                params![now, group_id],
            )?;
        }
    }
    tx.commit()?;
    list_groups_raw(db)
}
/// One-time import of `<data_dir>/sessions/*.json`; the directory is renamed afterwards.
fn import_json(db: &mut Connection, data_dir: &Path) -> DbResult<()> {
    let dir = data_dir.join("sessions");
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string().into()),
    };
    let mut files: Vec<PathBuf> = rd
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".json") && !n.ends_with(".meta.json"))
        })
        .collect();
    files.sort();
    let mut imported = 0usize;
    let mut skipped = 0usize;
    let tx = db.transaction()?;
    for f in &files {
        let parsed = std::fs::read(f)
            .map_err(|e| e.to_string())
            .and_then(|raw| serde_json::from_slice::<Persisted>(&raw).map_err(|e| e.to_string()));
        let p = match parsed {
            Ok(p) if valid_id(&p.info.id) => p,
            Ok(p) => {
                tracing::warn!(
                    "import: {}: invalid session id {:?}",
                    f.display(),
                    p.info.id
                );
                skipped += 1;
                continue;
            }
            Err(e) => {
                tracing::warn!("import: {}: {e}", f.display());
                skipped += 1;
                continue;
            }
        };
        if !p.messages.iter().all(attachments::valid_import) {
            tracing::warn!("skipping legacy JSON session with an unsupported image reference");
            skipped += 1;
            continue;
        }
        if exists(&tx, &p.info.id)? {
            continue;
        }
        let extra = Extra {
            reported: p.reported,
            context_notice: false,
            model_explicit: p.model_explicit,
        };
        tx.execute(
            "INSERT INTO sessions (id, info, cwd, title, name, created_at, updated_at, extra, parent, pinned_at, closed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                p.info.id,
                serde_json::to_string(&p.info)?,
                p.info.cwd,
                p.info.title,
                p.info.name,
                p.info.created_at,
                p.info.updated_at,
                serde_json::to_string(&extra)?,
                p.info.parent,
                p.info.pinned_at,
                p.info.closed_at
            ],
        )?;
        for (seq, m) in p.messages.iter().enumerate() {
            let data = serde_json::to_string(m)?;
            let meta = serde_json::to_string(&compute_layout_meta(seq as u64, m))?;
            tx.execute(
                "INSERT INTO messages (session_id, seq, id, time, data, layout_meta)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![p.info.id, seq as i64, m.id, m.time, data, meta],
            )?;
        }
        imported += 1;
    }
    tx.commit()?;
    let mut target = data_dir.join("sessions.imported");
    if target.exists() {
        target = data_dir.join(format!("sessions.imported.{}", ref_proto::now_ms()));
    }
    std::fs::rename(&dir, &target)
        .map_err(|e| format!("renaming {} failed: {e}", dir.display()))?;
    tracing::info!(
        imported,
        skipped,
        "imported legacy JSON sessions into {}; moved files to {}",
        DB_FILE,
        target.display()
    );
    Ok(())
}

#[cfg(test)]
pub(crate) mod final_probe {
    use super::*;
    pub(crate) fn disk(db: &Connection, sid: &str) -> Vec<Vec<SqlValue>> {
        super::tests::snapshot(db, sid)
    }
    use std::sync::{LazyLock, OnceLock, atomic::AtomicUsize};
    use std::time::Instant;

    // Only after the writer lock and DB gates have been released. This
    // drains the existing FIFO without producing another barrier receipt.
    pub(crate) fn fence(store: &Store, sid: &str, d: Instant) -> Result<bool, ()> {
        if !valid_id(sid) || Instant::now() >= d {
            return Err(());
        }
        let (tx, rx) = mpsc::channel();
        store
            .tx
            .send(Cmd::Exists(sid.to_owned(), tx))
            .map_err(|_| ())?;
        w3_db::receive_before(&rx, d)?.map_err(|_| ())
    }

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    pub(crate) enum Point {
        FirstReceived,
        Batch,
        LiveStart,
        CheckedQueued,
        CheckedStart,
        Staged,
        Committed,
        BeforeCheck,
        BeforeAnswer,
        Answered,
        Flush,
        Delete,
        Start,
        Settled,
        WaitingRun,
        Received,
        Skipped,
        Flushed,
        WatchExit,
        BeforeCleanup,
        AfterCleanup,
        Aborted,
        FlushQueued,
        AwaitSave,
        AwaitBarrier,
        WorkerReturned,
        LiveSkipped,
        BindingRejected,
        BeforeFinishPersist,
    }

    pub(crate) struct WorkerEnd(pub(crate) PathBuf);

    impl Drop for WorkerEnd {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                hit(&self.0, "", Point::WorkerReturned);
            }
        }
    }

    type Key = (PathBuf, String, Point);
    // SQLite normalizes '..' and may use a different platform path prefix.
    // Each synthetic database has its own random directory and fixed leaf.
    fn key(path: &Path, sid: &str, point: Point) -> Key {
        let dir = path.parent().and_then(Path::file_name).unwrap_or_default();
        (
            PathBuf::from(dir).join(path.file_name().unwrap_or_default()),
            sid.into(),
            point,
        )
    }

    static GATES: LazyLock<Mutex<HashMap<Key, Arc<Signal>>>> = LazyLock::new(Default::default);
    struct Signal {
        count: AtomicUsize,
        at: OnceLock<Instant>,
        ready: mpsc::SyncSender<()>,
        notify: tokio::sync::Notify,
        resume: Mutex<Option<mpsc::Receiver<()>>>,
        expected: OnceLock<(Option<Cached>, usize, bool)>,
        matched: AtomicBool,
        expired: AtomicBool,
    }

    pub(crate) struct Gate {
        key: Key,
        signal: Arc<Signal>,
        ready: mpsc::Receiver<()>,
        go: mpsc::SyncSender<()>,
    }

    pub(crate) fn arm(path: &Path, sid: &str, point: Point) -> Gate {
        register(path, sid, point, false)
    }

    pub(crate) fn pause(path: &Path, sid: &str, point: Point) -> Gate {
        assert!(matches!(
            point,
            Point::FirstReceived
                | Point::LiveStart
                | Point::Staged
                | Point::Committed
                | Point::BeforeCheck
                | Point::BeforeAnswer
                | Point::Flush
                | Point::BeforeFinishPersist
        ));
        register(path, sid, point, true)
    }

    fn register(path: &Path, sid: &str, point: Point, hold: bool) -> Gate {
        let key = key(path, sid, point);
        let (tx, ready) = mpsc::sync_channel(1);
        let (go, rx) = mpsc::sync_channel(1);
        let signal = Arc::new(Signal {
            count: AtomicUsize::new(0),
            at: OnceLock::new(),
            ready: tx,
            notify: tokio::sync::Notify::new(),
            resume: Mutex::new(hold.then_some(rx)),
            expected: OnceLock::new(),
            matched: AtomicBool::new(false),
            expired: AtomicBool::new(false),
        });
        let old = GATES.lock().unwrap().insert(key.clone(), signal.clone());
        assert!(old.is_none(), "duplicate gate");
        Gate {
            key,
            signal,
            ready,
            go,
        }
    }

    impl Gate {
        pub(crate) fn count(&self) -> usize {
            self.signal.count.load(Ordering::Acquire)
        }
        pub(crate) fn at(&self) -> Instant {
            *self.signal.at.get().expect("probe not hit")
        }
        pub(crate) fn reached(&self, limit: Duration) -> bool {
            (self.count() != 0 || self.ready.recv_timeout(limit).is_ok())
                && (self.signal.expected.get().is_none()
                    || self.signal.matched.load(Ordering::Acquire))
                && !self.signal.expired.load(Ordering::Acquire)
        }
        pub(crate) async fn seen_before(&self, n: usize, d: Instant) -> bool {
            if n == 0 || Instant::now() >= d {
                return false;
            }
            if self.count() == 0
                && tokio::time::timeout_at(d.into(), self.signal.notify.notified())
                    .await
                    .is_err()
            {
                return false;
            }
            // Only the first hit notifies.
            while self.count() < n && Instant::now() < d {
                tokio::task::yield_now().await;
            }
            self.reached(Duration::ZERO) && self.count() == n && Instant::now() < d
        }
        pub(crate) async fn wait(&self) {
            if self.count() == 0 {
                assert!(
                    tokio::time::timeout(Duration::from_secs(10), self.signal.notify.notified())
                        .await
                        .is_ok(),
                    "probe timeout"
                );
            }
            assert!(self.reached(Duration::ZERO));
        }
        pub(crate) fn release(&self) {
            let _ = self.go.try_send(());
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            self.release();
            GATES.lock().unwrap().remove(&self.key);
            if !std::thread::panicking() {
                assert!(!self.signal.expired.load(Ordering::Acquire));
            }
        }
    }

    pub(crate) fn hit(path: &Path, sid: &str, point: Point) {
        let signal = GATES.lock().unwrap().get(&key(path, sid, point)).cloned();
        let Some(s) = signal else {
            return;
        };
        s.at.get_or_init(Instant::now);
        if s.count.fetch_add(1, Ordering::AcqRel) != 0 {
            return;
        }
        let _ = s.ready.try_send(());
        s.notify.notify_one();
        let rx = s.resume.lock().unwrap().take();
        if let Some(rx) = rx
            && rx.recv_timeout(Duration::from_secs(22)).is_err()
        {
            s.expired.store(true, Ordering::Release);
        }
    }

    // Only used for the cache white box with a unique random sid.
    fn lookup(sid: &str, point: Point) -> Option<Arc<Signal>> {
        GATES
            .lock()
            .unwrap()
            .iter()
            .find(|((_, id, p), _)| id == sid && *p == point)
            .map(|(_, signal)| signal.clone())
    }

    pub(super) fn expect(
        sid: &str,
        point: Point,
        expected: Option<Cached>,
        total: usize,
        has_last: bool,
    ) {
        assert!(
            lookup(sid, point)
                .expect("armed")
                .expected
                .set((expected, total, has_last))
                .is_ok()
        );
    }

    pub(super) fn observe(
        sid: &str,
        point: Point,
        cache: &HashMap<String, Cached>,
        total: usize,
        base: Option<&TextBase>,
    ) {
        let Some(s) = lookup(sid, point) else {
            return;
        };
        let Some((expected, n, last)) = s.expected.get() else {
            return;
        };
        let ok = total == *n
            && cache.get(sid) == expected.as_ref()
            && cache.contains_key("control")
            && base.is_some_and(|b| b.last.lock().unwrap().is_some() == *last);
        s.matched.store(ok, Ordering::Release);
    }

    pub(crate) struct Watch(pub(crate) PathBuf, pub(crate) String);
    impl Drop for Watch {
        fn drop(&mut self) {
            hit(&self.0, &self.1, Point::WatchExit);
        }
    }
}

// Test fixtures need the end of the resource-owning section, not a FIFO barrier,
// a Close reply, a watcher exit or a claim that the OS thread has been joined.
#[cfg(test)]
pub(crate) mod w3_db {
    use super::*;
    use std::sync::{LazyLock, MutexGuard, TryLockError, Weak, atomic::AtomicUsize};
    use std::time::Instant;

    pub(super) struct End {
        starts: AtomicUsize,
        exits: AtomicUsize,
        done: mpsc::Sender<()>,
    }

    pub(crate) struct Watch {
        dir: PathBuf,
        end: Arc<End>,
        done: Mutex<mpsc::Receiver<()>>,
    }

    type Registry = HashMap<PathBuf, Weak<End>>;
    static WATCHES: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

    // No I/O, waiting on a channel, callbacks or assertions under this lock.
    fn registry() -> Result<MutexGuard<'static, Registry>, ()> {
        for _ in 0..1024 {
            match WATCHES.try_lock() {
                Ok(g) => return Ok(g),
                Err(TryLockError::WouldBlock) => std::thread::yield_now(),
                Err(TryLockError::Poisoned(_)) => return Err(()),
            }
        }
        Err(())
    }

    pub(crate) fn arm(dir: &Path) -> Result<Watch, ()> {
        let dir = std::path::absolute(dir).map_err(|_| ())?;
        let (tx, rx) = mpsc::channel();
        let end = Arc::new(End {
            starts: AtomicUsize::new(0),
            exits: AtomicUsize::new(0),
            done: tx,
        });
        let mut table = registry()?;
        if table.contains_key(&dir) {
            return Err(());
        }
        table.insert(dir.clone(), Arc::downgrade(&end));
        Ok(Watch {
            dir,
            end,
            done: Mutex::new(rx),
        })
    }

    pub(super) fn started(dir: &Path) -> Option<Arc<End>> {
        let table = registry().ok()?;
        let end = table.get(dir)?.upgrade()?;
        end.starts.fetch_add(1, Ordering::SeqCst);
        Some(end)
    }

    pub(super) fn retired(end: Option<Arc<End>>) {
        if let Some(end) = end {
            end.exits.fetch_add(1, Ordering::SeqCst);
            let _ = end.done.send(());
        }
    }

    pub(crate) fn receive_before<T>(rx: &mpsc::Receiver<T>, d: Instant) -> Result<T, ()> {
        let now = Instant::now();
        if now >= d {
            return Err(());
        }
        let value = rx
            .recv_timeout(d.saturating_duration_since(now))
            .map_err(|_| ())?;
        (Instant::now() < d).then_some(value).ok_or(())
    }

    impl Watch {
        pub(crate) fn wait_until(&mut self, d: Instant) -> bool {
            let Ok(rx) = self.done.get_mut() else {
                return false;
            };
            if receive_before(rx, d).is_err() {
                eprintln!(
                    "store exit not observed: starts={} exits={} expired={}",
                    self.end.starts.load(Ordering::SeqCst),
                    self.end.exits.load(Ordering::SeqCst),
                    Instant::now() >= d,
                );
                return false;
            }
            let Ok(table) = registry() else {
                return false;
            };
            table
                .get(&self.dir)
                .is_some_and(|w| w.ptr_eq(&Arc::downgrade(&self.end)))
                && self.end.starts.load(Ordering::SeqCst) == 1
                && self.end.exits.load(Ordering::SeqCst) == 1
                && Instant::now() < d
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            if let Ok(mut table) = registry()
                && table
                    .get(&self.dir)
                    .is_some_and(|w| w.ptr_eq(&Arc::downgrade(&self.end)))
            {
                table.remove(&self.dir);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ref_proto::*;

    fn tmp() -> PathBuf {
        let name = format!("ref-store-test-{}", crate::util::random_hex(8));
        let d = crate::ops::tests::scratch_dir().join(name);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn info(id: &str, cwd: &str, updated: i64) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            name: "名前".into(),
            title: "t".into(),
            agent: "build".into(),
            model: ModelRef::default(),
            cwd: cwd.into(),
            created_at: 1,
            updated_at: updated,
            status: SessionStatus::Idle,
            attached: 0,
            live: false,
            parent: None,
            must_report: true,
            context: ContextUsage::default(),
            todos: Vec::new(),
            busy_since: None,
            last_error: None,
            pinned_at: None,
            closed_at: None,
            goal: None,
        }
    }

    fn msg(id: &str, text: &str) -> Message {
        Message {
            id: id.into(),
            role: Role::User,
            time: 1,
            time_end: None,
            source: MessageSource::Human,
            parts: vec![Part::Text {
                text: text.into(),
                time: 1,
            }],
            model: None,
            agent: None,
            usage: None,
            error: None,
            goal_context: None,
        }
    }

    fn persisted(id: &str, cwd: &str, updated: i64, messages: Vec<Message>) -> Persisted {
        Persisted {
            info: info(id, cwd, updated),
            messages,
            reported: false,
            context_notice: false,
            model_explicit: false,
            window_start_seq: 0,
            force_persist: false,
        }
    }

    fn rows(path: &Path, id: &str) -> Vec<(i64, String)> {
        let c = Connection::open(path).unwrap();
        let mut st = c
            .prepare("SELECT seq, id FROM messages WHERE session_id = ?1 ORDER BY seq")
            .unwrap();
        st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    #[test]
    fn v5_inline_and_v6_refs_reopen() {
        use crate::attachments::{Key, tests::picture};
        let dir = tmp();
        let path = dir.join(DB_FILE);
        let mut legacy = msg("legacy", "inline");
        let old = ImageData::new("image/png", "aGlzdG9yeQ==");
        legacy.parts.push(Part::Image {
            image: old.clone(),
            name: None,
        });
        let original = serde_json::to_string(&legacy).unwrap();
        {
            // Construct a pre-attachment v5 database before the first Store checkout.
            let mut db = open(&dir, &path).unwrap();
            db.execute_batch("DROP TABLE attachment_store; PRAGMA user_version=5;")
                .unwrap();
            let p = persisted("s", "/", 1, vec![legacy]);
            let mut count = 0;
            save(&mut db, &mut HashMap::new(), &mut count, &p).unwrap();
        }
        let store = Store::new(dir.clone());
        let mut p = store.load("s").unwrap();
        assert_eq!(serde_json::to_string(&p.messages[0]).unwrap(), original);
        let depot = store.attachments().unwrap();
        let new = depot.publish(picture()).unwrap();
        let key = Key::parse(&new).unwrap().unwrap();
        let mut mixed = msg("mixed", "old + new");
        for image in [old.clone(), new.clone()] {
            mixed.parts.push(Part::Image { image, name: None });
        }
        p.messages.push(mixed.clone());
        store.save(p);
        let mut p = store.load("s").unwrap();
        p.info.name = "changed".into();
        store.save(p);
        store.close().unwrap();
        drop(depot);
        let sessions = dir.join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let forged = persisted("forged", "/", 1, vec![mixed]);
        std::fs::write(
            sessions.join("forged.json"),
            serde_json::to_vec(&forged).unwrap(),
        )
        .unwrap();
        let store = Store::new(dir.clone());
        assert!(!store.exists("forged"));
        assert!(dir.join("sessions.imported/forged.json").is_file());
        let db = Connection::open(&path).unwrap();
        let saved: String = db
            .query_row("SELECT data FROM messages WHERE seq=0", [], |r| r.get(0))
            .unwrap();
        assert_eq!(saved, original);
        let rows = store.load_messages_range("s", 0, 2).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(matches!(&rows[1].parts[1], Part::Image {image, ..} if image == &old));
        assert!(matches!(&rows[1].parts[2], Part::Image {image, ..} if image == &new));
        let (page, _, _) = store.load_messages_before("s", 2, 10, 1 << 20, 2).unwrap();
        assert!(matches!(&page[1].parts[2], Part::Image {image, ..}
            if image.id.as_deref() == Some("mixed:2:0")));
        assert!(store.attachments().unwrap().read(&key).is_ok());
        store.close().unwrap();
        db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(migrate(&db).is_err());
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn mixed_store() -> (PathBuf, Store, ImageData) {
        let dir = tmp();
        let store = Store::new(dir.clone());
        let image = store
            .attachments()
            .unwrap()
            .publish(attachments::tests::picture())
            .unwrap();
        let mut m = msg("image", "keep");
        m.parts.push(Part::Image {
            image: image.clone(),
            name: None,
        });
        store.save(persisted(
            "s",
            "/",
            1,
            vec![msg("first", "one"), m, msg("last", "two")],
        ));
        store.flush().unwrap();
        (dir, store, image)
    }

    type Stop = (mpsc::SyncSender<()>, mpsc::Receiver<()>);
    static PAUSES: std::sync::LazyLock<Mutex<HashMap<String, Stop>>> =
        std::sync::LazyLock::new(Default::default);

    pub(super) fn pause_after_probe(sid: &str) {
        let pause = PAUSES.lock().unwrap().remove(sid);
        if let Some((ready, resume)) = pause {
            ready.send(()).unwrap();
            resume.recv_timeout(DB_BUSY_TIMEOUT).unwrap();
        }
    }

    pub(super) fn snapshot(db: &Connection, sid: &str) -> Vec<Vec<SqlValue>> {
        let mut result = Vec::new();
        for sql in [
            "SELECT id,info,cwd,title,name,created_at,updated_at,extra,parent,pinned_at,closed_at,stashed_resume
             FROM sessions WHERE id=?1",
            "SELECT seq,id,time,data,layout_meta FROM messages WHERE session_id=?1 ORDER BY seq",
        ] {
            let mut stmt = db.prepare(sql).unwrap();
            let n = stmt.column_count();
            let mut rows = stmt.query([sid]).unwrap();
            while let Some(r) = rows.next().unwrap() {
                result.push((0..n).map(|i| r.get(i).unwrap()).collect());
            }
        }
        result
    }
    fn delivered(a: &Store, p: Persisted, base: Arc<TextBase>) -> Result<(), String> {
        let force = p.force_persist;
        let done = a.save_checked(p, base)?.wait(DB_BUSY_TIMEOUT)?;
        assert!(!force || done == SaveResult::Committed);
        Ok(())
    }

    fn legacy(dir: &Path, sid: &str, messages: Vec<Message>) {
        let source = dir.join("sessions");
        assert!(std::fs::create_dir_all(&source).is_ok());
        let data = serde_json::to_vec(&persisted(sid, "/", 1, messages))
            .unwrap_or_else(|_| panic!("legacy data"));
        assert!(std::fs::write(source.join(format!("{sid}.json")), data).is_ok());
    }

    fn history(ids: &[&str], summary: Option<usize>) -> Vec<Message> {
        ids.iter()
            .enumerate()
            .map(|(i, id)| {
                let mut m = msg(id, &format!("body-{i}"));
                if summary == Some(i) {
                    m.source = MessageSource::Compaction;
                }
                m
            })
            .collect()
    }

    #[test]
    fn legacy_cross_epoch_ids_are_preserved() {
        use base64::Engine as _;
        let dir = tmp();
        let mut messages = history(&["x", "c", "x", "tail"], Some(1));
        for i in [0, 2, 3] {
            let mut buf = std::io::Cursor::new(Vec::new());
            let pixels = image::RgbaImage::from_pixel(2, 2, image::Rgba([i as u8, 0, 0, 255]));
            assert!(pixels.write_to(&mut buf, image::ImageFormat::Png).is_ok());
            let image = ImageData::new(
                "image/png",
                base64::engine::general_purpose::STANDARD.encode(buf.into_inner()),
            );
            messages[i].parts.push(Part::Image { image, name: None });
        }
        legacy(&dir, "s", messages.clone());
        legacy(&dir, "other", vec![messages[0].clone()]);
        for _ in 0..3 {
            let a = Store::new(dir.clone());
            assert!(a.exists("s") && dir.join("sessions.imported/s.json").is_file());
            let all = a
                .load("s")
                .unwrap_or_else(|_| panic!("raw history"))
                .messages;
            assert!(
                all.len() == 4
                    && all
                        .iter()
                        .zip(&messages)
                        .all(|(m, orig)| crate::session::same_handoff_message(m, orig))
            );
            assert!(
                matches!(a.load_message("other", "x"), Ok(Some(m)) if m.raw_text() == "body-0")
            );
            assert!(a.load_message("s", "x").is_err());
            let strict = a
                .load_messages_range_strict("s", 1, 4)
                .unwrap_or_else(|_| panic!("strict epoch"));
            assert!(
                strict.first_summary == Some(true)
                    && strict.writable_start == 3
                    && strict.messages.len() == 1
                    && strict.messages[0].id == "tail"
            );
            assert!(strict.dup_anchor.is_some_and(|m| m.id == "history-dup@2"));
            let page = a
                .load_display_range("s", 0, 3, 3)
                .unwrap_or_else(|_| panic!("projected history"));
            for i in [0, 2] {
                assert!(
                    page[i].id == format!("history-dup@{i}")
                        && page[i].source == MessageSource::Reminder
                );
                assert!(page[i].raw_text().contains(&messages[i].raw_text()));
                assert!(page[i].parts.iter().all(|p| matches!(p, Part::Text { .. })));
            }
            assert!(
                matches!(a.load_message("s", "tail"), Ok(Some(m)) if m.image("tail:1:0").is_some())
            );
            assert!(a.close().is_ok());
        }
        assert!(std::fs::remove_dir_all(dir).is_ok());
    }

    #[test]
    fn projected_names_are_stable_across_pages_and_indexes() {
        let dir = tmp();
        let mut messages = history(
            &[
                "x",
                "x",
                "history-dup@2",
                "history-dup@2@1",
                "history-gap@0",
                "history-dup@1",
                "history-dup@1@01",
                "history-gap@0@1",
            ],
            None,
        );
        messages[1].role = Role::Assistant;
        messages[1].source = MessageSource::Instructions {
            paths: vec!["private".into()],
        };
        messages[1].goal_context = Some(GoalInjection {
            text: "goal".into(),
            images: vec![attachments::tests::picture()],
        });
        messages[1].parts.push(Part::Tool {
            call_id: "private".into(),
            name: "private".into(),
            purpose: String::new(),
            input: serde_json::Value::Null,
            raw_input: "private".into(),
            state: ToolState::Done,
            output: Some("answer\nline".into()),
            meta: None,
            images: vec![attachments::tests::picture()],
            time: 1,
            time_end: None,
            run_at: None,
            provider_data: Some(serde_json::json!("private")),
        });
        legacy(&dir, "s", messages);
        let a = Store::new(dir.clone());
        assert!(a.exists("s"));
        let db = Connection::open(&a.path).unwrap_or_else(|_| panic!("open"));
        assert!(
            db.execute_batch("UPDATE messages SET data='{' WHERE seq=0")
                .is_ok()
        );
        for sql in ["", "DROP INDEX messages_id"] {
            assert!(db.execute_batch(sql).is_ok());
            let page = a
                .load_display_range("s", 0, 3, 8)
                .unwrap_or_else(|_| panic!("page"));
            assert!(
                page[0].id == "history-gap@0@2"
                    && page[1].id == "history-dup@1@1"
                    && page[2].id == "history-dup@2@2"
            );
            assert!(
                page[1].goal_context.is_none()
                    && page[1].parts.iter().all(|p| matches!(p, Part::Text { .. }))
            );
            let text = page[1].raw_text();
            assert!(
                text.contains("goal")
                    && text.contains("body-1")
                    && text.contains("answer\nline")
                    && !text.contains("private")
            );
            for (i, expected) in page.iter().enumerate() {
                let end = i as u64 + 1;
                let (one, s, e) = a
                    .load_messages_before("s", end, 10, 1, 8)
                    .unwrap_or_else(|_| panic!("byte limit"));
                assert!(s + 1 == end && e == end && one.len() == 1 && one[0].id == expected.id);
                assert!(a.load_message("s", &one[0].id).is_err());
            }
            assert!(a.load_messages_before("s", 3, 1, 4096, 2).is_err());
            assert!(a.load_display_range("s", 0, 3, 2).is_err());
        }
        assert!(
            db.execute_batch("UPDATE messages SET id='wrong' WHERE seq=1")
                .is_ok()
        );
        assert!(a.load_display_range("s", 1, 2, 8).is_err());
        assert!(db.execute_batch("DELETE FROM messages WHERE seq=2").is_ok());
        assert!(a.load_messages_before("s", 3, 2, 4096, 8).is_err());
        drop(db);
        assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
    }

    #[test]
    fn bound_row_requires_one_physical_hit() {
        let dir = tmp();
        let mut one = msg("x", "same");
        one.parts.push(Part::Image {
            image: attachments::tests::picture(),
            name: None,
        });
        legacy(&dir, "s", vec![one.clone(), one.clone(), one]);
        let a = Store::new(dir.clone());
        assert!(matches!(a.load_message("s", "absent"), Ok(None)));
        let db = Connection::open(&a.path).unwrap_or_else(|_| panic!("open"));
        assert!(matches!(a.load_bound("s", "x", Some(0)), Ok(None)));
        assert!(matches!(a.load_bound("s", "x", Some(1)), Ok(Some((0, _)))));
        assert!(a.load_bound("s", "x", Some(2)).is_err());
        assert!(a.message_seq("s", "x", Some(u64::MAX)).is_err());
        assert!(a.load_bound("s", "history-dup@1", None).is_err());
        for n in [3, 2] {
            assert!(a.load_message("s", "x").is_err() && a.message_seq("s", "x", None).is_err());
            assert!(
                db.execute("UPDATE messages SET data='{' WHERE seq=?1", [n - 1])
                    .is_ok()
            );
            assert!(a.load_message("s", "x").is_err());
            assert!(
                db.execute("DELETE FROM messages WHERE seq=?1", [n - 1])
                    .is_ok()
            );
        }
        assert!(matches!(a.load_message("s", "x"), Ok(Some(m)) if m.image("x:1:0").is_some()));
        assert!(db.execute_batch("UPDATE messages SET id='wrong'").is_ok());
        assert!(a.load_message("s", "wrong").is_err());
        assert!(
            db.execute_batch("UPDATE messages SET id='x',seq=-1")
                .is_ok()
        );
        assert!(a.message_seq("s", "x", None).is_err() && a.load_message("s", "x").is_err());
        drop(db);
        assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
    }

    #[test]
    fn prefix_check_covers_the_whole_batch() {
        let sid = crate::util::random_hex(24);
        let dir = tmp();
        let mut messages = history(&["q", "c", "q"], Some(1));
        messages[2].parts.push(Part::Image {
            image: attachments::tests::picture(),
            name: None,
        });
        legacy(&dir, &sid, messages);
        let a = Store::new(dir.clone());
        assert!(a.exists(&sid));
        let db = Connection::open(&a.path).unwrap_or_else(|_| panic!("open"));
        assert!(
            db.execute_batch(
                "CREATE TEMP TABLE old AS SELECT * FROM messages; DELETE FROM messages;
            INSERT INTO messages SELECT * FROM old ORDER BY seq DESC;"
            )
            .is_ok()
        );
        let check = |w, id: &str| a.check_prefix(&sid, w, vec!["free".into(), id.into()]);
        assert!(check(0, "q").is_ok() && check(0, "free").is_err() && check(0, "gap@1").is_err());
        assert!(check(1, "q").is_err() && check(1, "c").is_ok() && check(2, "c").is_err());
        assert!(check(u64::MAX, "q").is_err() && a.check_prefix("@", 0, vec![]).is_err());
        assert!(matches!(has_id_index(&db), Ok(true)));
        let (ready, paused) = mpsc::sync_channel(1);
        let (go, resume) = mpsc::sync_channel(1);
        PAUSES.lock().unwrap().insert(sid.clone(), (ready, resume));
        std::thread::scope(|scope| {
            let pending = scope.spawn(|| check(2, "second"));
            assert!(paused.recv_timeout(DB_BUSY_TIMEOUT).is_ok());
            // Whichever key was probed first, a new snapshot would see the other one.
            assert!(
                db.execute_batch(
                    "UPDATE messages SET id=CASE seq WHEN 0 THEN 'free' ELSE 'second' END
                WHERE seq<2"
                )
                .is_ok()
            );
            assert!(go.send(()).is_ok() && matches!(pending.join(), Ok(Ok(()))));
        });
        assert!(check(2, "second").is_err());
        assert!(
            db.execute_batch(
                "UPDATE messages SET id='q', data='{' WHERE seq=0; DROP INDEX messages_id"
            )
            .is_ok()
        );
        for index in [
            "",
            "CREATE INDEX messages_id ON messages(id,session_id)",
            "DROP INDEX messages_id; CREATE INDEX messages_id ON messages(session_id,id) WHERE seq>0",
        ] {
            assert!(db.execute_batch(index).is_ok() && matches!(has_id_index(&db), Ok(false)));
            assert!(check(1, "q").is_err() && check(1, "Q").is_ok());
            assert!(a.load_message(&sid, "q").is_err());
        }
        drop(db);
        assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
    }

    // Inspect the function's map at return, before the TextOnly command loop
    // would clear it. A second Store::load could simply rebuild the entry.
    fn check_plain_cache(db: &Connection, text_only: bool, original: &Message) {
        use serde_json::json;
        let cached = |p: &Persisted| Cached {
            info: hash_json(&(
                &p.info,
                &Extra {
                    reported: p.reported,
                    context_notice: p.context_notice,
                    model_explicit: p.model_explicit,
                },
            )),
            window_start_seq: 0,
            msgs: p.messages.iter().map(hash_json).collect(),
        };
        let load = |sid: &str, expected: Option<Cached>| {
            let neighbor = "neighbor";
            assert!(sid != neighbor && valid_id(sid) && valid_id(neighbor));
            let old = persisted(sid, "/", 9, vec![msg("stale", "old target")]);
            let other = persisted(neighbor, "/", 7, vec![msg("other", "untouched")]);
            let mut cache = HashMap::<String, Cached>::from([
                (sid.into(), cached(&old)),
                (neighbor.into(), cached(&other)),
            ]);
            assert!(
                cache.len() == 2
                    && cache.get(sid) == Some(&cached(&old))
                    && cache.get(neighbor) == Some(&cached(&other))
                    && cache.get(sid) != expected.as_ref()
            );
            assert!(db.is_autocommit());
            let result = load_plain(db, &mut cache, sid, text_only);
            assert!(db.is_autocommit() && cache.len() == 1 + usize::from(expected.is_some()));
            assert!(
                cache.get(neighbor) == Some(&cached(&other)) && cache.get(sid) == expected.as_ref()
            );
            result
        };

        let gap = persisted(
            "gap",
            "/",
            1,
            vec![msg("g0", "body-0"), msg("g2", "body-2")],
        );
        let rows = snapshot(db, "gap");
        assert!(rows.len() == 3);
        verify_rows(&rows[1..2], 0, &gap.messages[..1]);
        verify_rows(&rows[2..], 2, &gap.messages[1..]);
        let got = load("gap", None).unwrap_or_else(|_| panic!("gap read"));
        assert!(got.window_start_seq == 0 && json!(got) == json!(gap));

        let invalid = persisted("invalid", "/", 1, vec![msg("bad@id", "old")]);
        let rows = snapshot(db, "invalid");
        assert!(rows.len() == 2);
        let SqlValue::Text(raw) = &rows[0][1] else {
            panic!("invalid parent")
        };
        assert!(
            serde_json::from_str::<SessionInfo>(raw).is_ok_and(|i| json!(i) == json!(invalid.info))
        );
        verify_rows(&rows[1..], 0, &invalid.messages);
        let SqlValue::Text(data) = &rows[1][3] else {
            panic!("invalid fixture")
        };
        let decoded =
            serde_json::from_str::<Message>(data).unwrap_or_else(|_| panic!("decodable row"));
        assert!(!valid_id(&decoded.id) && json!(decoded) == json!(invalid.messages[0]));
        let result = load("invalid", (!text_only).then(|| cached(&invalid)));
        if text_only {
            assert!(matches!(result, Err(e) if e.0 == conflict().0));
        } else {
            assert!(result.is_ok_and(|p| json!(p) == json!(invalid)));
        }

        let image = persisted("image", "/", 1, vec![original.clone()]);
        let rows = snapshot(db, "image");
        assert!(rows.len() == 2);
        verify_rows(&rows[1..], 0, &image.messages);
        let mut projected = image.clone();
        let Part::Image {
            image: reference, ..
        } = &mut projected.messages[0].parts[1]
        else {
            panic!("reference fixture")
        };
        assert!(reference.data.is_empty() && reference.id.is_some() && reference.size.is_some());
        reference.id = None;
        reference.size = None;
        assert!(cached(&image).msgs != cached(&projected).msgs);
        let got = load("image", Some(cached(&image))).unwrap_or_else(|_| panic!("image read"));
        let want = if text_only { &projected } else { &image };
        assert!(json!(got) == json!(want));

        assert!(snapshot(db, "absent").is_empty());
        assert!(matches!(load("absent", None), Err(e) if e.0 == "Session not found: absent"));
        let rows = snapshot(db, "info");
        assert!(matches!(&rows[0][1], SqlValue::Text(raw) if raw == "{"));
        assert!(
            matches!(load("info", None), Err(e) if e.0.starts_with("Session info is corrupt: "))
        );
    }

    #[test]
    fn plain_load_reads_one_snapshot() {
        use serde_json::json;
        struct Release(mpsc::SyncSender<()>);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = self.0.try_send(());
            }
        }
        let mut mixed = [0usize; 2];
        for mode in ["shared", "text"] {
            let root = HistoryRoot::new();
            let cases = ["rollback", "delete", "replace"].map(|kind| {
                let sid = crate::util::random_hex(24);
                legacy(&root.dir, &sid, vec![msg("m", "old")]);
                (kind, sid)
            });
            legacy(
                &root.dir,
                "tolerant",
                history(&["x", "bad", "hole", "x"], None),
            );
            legacy(&root.dir, "gap", history(&["g0", "g1", "g2"], None));
            legacy(&root.dir, "info", vec![msg("m", "old")]);
            legacy(&root.dir, "invalid", vec![msg("bad@id", "old")]);
            let mut image = msg("ref", "image");
            root.run("shared", |a, _| {
                let depot = a.attachments().unwrap_or_else(|_| panic!("depot"));
                let original = depot
                    .publish(attachments::tests::picture())
                    .unwrap_or_else(|_| panic!("publish"));
                assert!(
                    original.id.is_some() && original.size.is_some() && original.data.is_empty()
                );
                image.parts.push(Part::Image {
                    image: original,
                    name: Some("name".into()),
                });
                a.save(persisted("image", "/", 1, vec![image.clone()]));
                assert!(a.flush().is_ok());
            });
            root.run(mode, |a, db| {
                assert!(db.execute_batch("UPDATE sessions SET extra='{' WHERE id='tolerant';
                    UPDATE messages SET data='{' WHERE session_id='tolerant' AND seq=1;
                    DELETE FROM messages WHERE session_id='tolerant' AND seq=2;
                    UPDATE sessions SET info='{' WHERE id='info';").is_ok());
                let p = a.load("tolerant").unwrap_or_else(|_| panic!("tolerant read"));
                assert!(p.window_start_seq == 0 && !p.reported && !p.model_explicit && !p.context_notice);
                assert!(json!(p.messages) == json!([msg("x", "body-0"), msg("x", "body-3")]));
                assert!(a.load("absent").is_err() && a.load("info").is_err());
                assert!(a.load("invalid").is_err() == (mode == "text"));
                assert!(a.reference_lease() == Ok(mode != "text"));
                assert!(matches!(db.execute("DELETE FROM messages WHERE session_id='gap' AND seq=1", []), Ok(1)));
                check_plain_cache(db, mode == "text", &image);
                if mode == "text" && let Part::Image { image, .. } = &mut image.parts[1] {
                    image.id = None;
                    image.size = None;
                }
                let p = a.load("image").unwrap_or_else(|_| panic!("reference"));
                assert!(json!(p.messages) == json!([image]));

                for (kind, sid) in &cases {
                    let old = persisted(sid, "/", 1, vec![msg("m", "old")]);
                    let mut new = persisted(sid, "/", 2, vec![msg("m", "new")]);
                    new.reported = true;
                    let read = || a.load(sid).unwrap_or_else(|_| panic!("plain load"));
                    assert!(json!(read()) == json!(old));
                    let (ready, paused) = mpsc::sync_channel(1);
                    let (go, resume) = mpsc::sync_channel(1);
                    let prior = PAUSES.lock().unwrap().insert(sid.clone(), (ready, resume));
                    assert!(prior.is_none());
                    let first = std::thread::scope(|scope| {
                        let pending = scope.spawn(read);
                        // Release before the scope joins even on a writer panic.
                        let release = Release(go);
                        let hit = paused.recv_timeout(DB_BUSY_TIMEOUT).is_ok();
                        let unused = PAUSES.lock().unwrap().remove(sid);
                        assert!(hit && unused.is_none());
                        let tx = db.unchecked_transaction().unwrap_or_else(|_| panic!("writer"));
                        if *kind == "delete" {
                            assert!(matches!(tx.execute("DELETE FROM messages WHERE session_id=?1", [sid]), Ok(1)));
                            assert!(matches!(tx.execute("DELETE FROM sessions WHERE id=?1", [sid]), Ok(1)));
                        } else {
                            let info = json!(new.info).to_string();
                            let extra = json!({"reported":true}).to_string();
                            let data = json!(new.messages[0]).to_string();
                            let layout = json!(compute_layout_meta(0, &new.messages[0])).to_string();
                            assert!(matches!(tx.execute("UPDATE sessions SET info=?2,extra=?3,updated_at=2 WHERE id=?1",
                                params![sid, info, extra]), Ok(1)));
                            assert!(matches!(tx.execute("UPDATE messages SET data=?2,layout_meta=?3 WHERE session_id=?1",
                                params![sid, data, layout]), Ok(1)));
                        }
                        if *kind == "rollback" { assert!(tx.rollback().is_ok()); } else { assert!(tx.commit().is_ok()); }
                        let actual = snapshot(db, sid);
                        if *kind == "delete" { assert!(actual.is_empty()); } else {
                            verify_rows(&actual[1..], 0, if *kind == "rollback" { &old.messages } else { &new.messages });
                        }
                        assert!(release.0.send(()).is_ok());
                        pending.join().unwrap_or_else(|_| panic!("reader"))
                    });
                    match *kind {
                        "delete" => assert!(matches!(a.load(sid), Err(e) if e == format!("Session not found: {sid}"))),
                        "replace" => assert!(json!(read()) == json!(new)),
                        _ => assert!(json!(read()) == json!(old)),
                    }
                    if json!(first) != json!(old) {
                        let mut hybrid = old;
                        hybrid.messages = match *kind {
                            "delete" => Vec::new(),
                            "replace" => new.messages,
                            _ => panic!("mixed rollback"),
                        };
                        assert!(json!(first) == json!(hybrid), "unexpected read");
                        mixed[usize::from(*kind == "replace")] += 1;
                    }
                }
            });
        }
        assert_eq!(mixed, [0, 0], "mixed delete and replacement reads");
    }

    #[test]
    fn trimmed_windows_release_spare_slots() {
        use crate::session::same_handoff_message as same;
        const N: u64 = 4096;
        let mut oversized = [0usize; 3];
        for mode in ["shared", "text"] {
            let root = HistoryRoot::new();
            let mut windows = Vec::new();
            for sid in ["same", "cross", "invalid", "bad", "badrepeat", "long"] {
                let cross = sid == "cross";
                let mut initial = vec![msg("x", "start")];
                if cross {
                    initial.extend(history(&["summary"], Some(0)));
                }
                initial.extend((0..N).map(|i| msg(&format!("i{i}"), "a")));
                let barrier = initial.len() as u64;
                if sid != "long" {
                    initial.push(msg(
                        match sid {
                            "invalid" => "bad@id",
                            "bad" => "y",
                            _ => "x",
                        },
                        "barrier",
                    ));
                }
                legacy(&root.dir, sid, initial);
                windows.push((sid, u64::from(cross), barrier));
            }
            root.run("shared", |_, db| {
                assert!(matches!(
                    db.execute(
                        "UPDATE messages SET data='{' WHERE session_id IN ('bad','badrepeat')
                    AND seq=?1",
                        [N + 1]
                    ),
                    Ok(2)
                ));
            });
            root.run(mode, |a, db| {
                assert!(a.load_messages_range_strict("badrepeat", 0, N + 2).is_err());
                let LiveLoad { mut p, base, .. } = a
                    .load_for_live("long")
                    .unwrap_or_else(|_| panic!("untrimmed"));
                let all = a
                    .load_messages_range_strict("long", 0, N + 1)
                    .unwrap_or_else(|_| panic!("long range"));
                assert!(p.window_start_seq == 0 && p.messages.len() as u64 == N + 1);
                assert!(
                    all.writable_start == 0
                        && all.dup_anchor.is_none()
                        && all.messages.len() == p.messages.len()
                );
                assert!(
                    p.messages
                        .iter()
                        .zip(&all.messages)
                        .all(|(x, y)| same(x, y))
                );
                p.messages.pop();
                committed(a, db, &p, &base);
                assert!(a.load("long").is_ok_and(|p| p.messages.len() as u64 == N));

                for &(sid, start, barrier) in &windows[..4] {
                    let w = barrier + 1;
                    let anchor = a
                        .load_display_range(sid, barrier, w, w)
                        .unwrap_or_else(|_| panic!("display"))
                        .remove(0);
                    if sid == "bad" {
                        assert!(same(&anchor, &crate::session::history_gap(barrier)));
                    } else {
                        assert!(
                            anchor.id == format!("history-dup@{barrier}")
                                && anchor.raw_text().contains("barrier")
                        );
                    }
                    let mut tail = Vec::new();
                    for target in [1, 3, 4] {
                        let end = w + tail.len() as u64;
                        let seal = walk_rows(db, sid, start, end, |_, _, _| Ok(()))
                            .unwrap_or_else(|_| panic!("raw seal"));
                        let strict = a
                            .load_messages_range_strict(sid, start, end)
                            .unwrap_or_else(|_| panic!("range"));
                        let LiveLoad {
                            mut p,
                            base,
                            dup_anchor,
                        } = a
                            .load_for_live(sid)
                            .unwrap_or_else(|_| panic!("live window"));
                        assert!(strict.seal == seal && strict.first_summary == Some(start == 1));
                        assert!(strict.writable_start == w && p.window_start_seq == w);
                        assert!(base.floor() == if mode == "text" { w } else { 0 });
                        assert!(base.id_floor() == if sid == "bad" { 0 } else { w });
                        assert!(
                            [strict.dup_anchor, dup_anchor]
                                .iter()
                                .all(|m| m.as_ref().is_some_and(|m| same(m, &anchor)))
                        );
                        for (i, messages) in [&strict.messages, &p.messages].into_iter().enumerate()
                        {
                            assert!(
                                messages.len() == tail.len()
                                    && messages.iter().zip(&tail).all(|(x, y)| same(x, y))
                            );
                            oversized[i] += usize::from(messages.capacity() > 2 * tail.len());
                        }
                        while tail.len() < target {
                            tail.push(msg(&format!("t{}", tail.len()), "tail"));
                        }
                        p.messages.clone_from(&tail);
                        committed(a, db, &p, &base);
                    }
                }
            });
            root.run(mode, |a, _| {
                for &(sid, _, barrier) in &windows[..4] {
                    let live = a
                        .load_for_live(sid)
                        .unwrap_or_else(|_| panic!("tail reopened"));
                    assert!(live.p.window_start_seq == barrier + 1 && live.p.messages.len() == 4);
                    assert!(
                        live.p
                            .messages
                            .iter()
                            .enumerate()
                            .all(|(i, m)| same(m, &msg(&format!("t{i}"), "tail")))
                    );
                    if sid != "invalid" || mode != "text" {
                        let p = a.load(sid).unwrap_or_else(|_| panic!("full history"));
                        assert!(p.messages.len() as u64 == barrier + 5 - u64::from(sid == "bad"));
                    }
                }
            });
            // Measure the actual installation, not persisted() or any later Undo truncate.
            root.runtime.block_on(async {
                use crate::ops::{
                    get_or_load,
                    tests::{barrier_fixture, close_history, new_live},
                };
                let (hub, _control, db) = barrier_fixture(true, mode == "text").await;
                let mut capacities = Vec::new();
                for k in [0, 1, 3] {
                    let seed = new_live(&hub).await;
                    seed.lock().messages =
                        (0..N + 1 + k).map(|i| msg(&format!("w{i}"), "a")).collect();
                    close_history(&hub, &seed).await;
                    assert!(matches!(
                        db.execute(
                            "UPDATE messages SET data='{' WHERE session_id=?1 AND seq=?2",
                            params![seed.id, N]
                        ),
                        Ok(1)
                    ));
                    let live = get_or_load(&hub, &seed.id)
                        .await
                        .unwrap_or_else(|_| panic!("winner"));
                    assert!(hub.store.flush().is_ok() && crate::ops::registered(&hub, &live));
                    let st = live.lock();
                    assert!(
                        !st.text_base.conflicted()
                            && st.window_start_seq == N + 1
                            && st.history_barrier
                    );
                    assert!(
                        st.messages.len() as u64 == k
                            && st
                                .messages
                                .iter()
                                .enumerate()
                                .all(|(i, m)| m.id == format!("w{}", N + 1 + i as u64))
                    );
                    capacities.push((st.messages.len(), st.messages.capacity()));
                }
                hub.close_db(db);
                oversized[2] += capacities
                    .iter()
                    .filter(|&&(len, cap)| cap > 2 * len)
                    .count();
            });
        }
        assert_eq!(
            oversized, [0; 3],
            "oversized strict, live and winner windows"
        );
    }

    #[test]
    fn duplicate_ids_close_only_the_unsafe_window() {
        for (ids, summary, bad, w) in [
            (vec!["x", "x"], None, None, 2),
            (vec!["x", "x", "t"], None, None, 2),
            (vec!["x", "y", "x", "x", "t"], None, None, 4),
            (vec!["x", "x", "t"], Some(1), None, 2),
            (vec!["x", "x", "c", "t"], Some(2), None, 2),
            (vec!["x", "bad", "x", "t"], None, Some(1), 3),
            (vec!["x", "x", "bad", "t"], None, Some(2), 3),
            (vec!["x", "x", "t"], None, Some(0), 2),
            (vec!["history-dup@0", "t"], None, None, 1),
        ] {
            let dir = tmp();
            legacy(&dir, "s", history(&ids, summary));
            let a = Store::new(dir.clone());
            assert!(a.exists("s"));
            let db = Connection::open(&a.path).unwrap_or_else(|_| panic!("open"));
            if let Some(seq) = bad {
                assert!(
                    db.execute("UPDATE messages SET data='{' WHERE seq=?1", [seq])
                        .is_ok()
                );
            }
            let LiveLoad { p, dup_anchor, .. } = a
                .load_for_live("s")
                .unwrap_or_else(|_| panic!("recover tail"));
            assert!(dup_anchor.is_some() == (w > summary.unwrap_or(0) as u64));
            if let Some(anchor) = dup_anchor {
                let page = a
                    .load_display_range("s", w - 1, w, w)
                    .unwrap_or_else(|_| panic!("barrier page"));
                assert!(crate::session::same_handoff_message(&anchor, &page[0]));
            }
            assert!(p.window_start_seq == w && p.messages.len() + w as usize == ids.len());
            assert!(
                db.execute_batch("UPDATE messages SET layout_meta='{}' WHERE id='t'")
                    .is_ok()
            );
            if ids.contains(&"t") {
                assert!(a.load_for_live("s").is_err());
            }
            drop(db);
            assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
        }
    }

    #[test]
    fn strict_window_reprobes_earlier_ids_outside_its_seal() {
        let dir = tmp();
        legacy(&dir, "s", history(&["x", "c", "x", "t"], Some(1)));
        let a = Store::new(dir.clone());
        let loaded = a
            .load_for_live("s")
            .unwrap_or_else(|_| panic!("cross-window"));
        assert!(loaded.base.id_floor() == 3 && loaded.base.ambiguous("x"));
        let db = Connection::open(&a.path).unwrap_or_else(|_| panic!("open"));
        let before = snapshot(&db, "s");
        a.save(persisted("s", "/", 3, vec![msg("x", "replacement")]));
        assert!(a.load_message("s", "x").is_err() && snapshot(&db, "s") == before);
        let strict = || {
            a.load_messages_range_strict("s", 1, 4)
                .unwrap_or_else(|_| panic!("strict"))
        };
        let first = strict();
        assert!(
            db.execute_batch("DROP INDEX messages_id; UPDATE messages SET id='t' WHERE seq=0")
                .is_ok()
        );
        let second = strict();
        assert!(
            first.seal == second.seal && first.writable_start == 3 && second.writable_start == 4
        );
        assert!(second.dup_anchor.is_some_and(|m| m.id == "history-dup@3"));
        assert!(loaded.base.ambiguous("x") && !loaded.base.ambiguous("t"));
        assert!(delivered(&a, loaded.p, loaded.base).is_err());
        drop(db);
        assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
    }

    #[test]
    fn frozen_inline_and_reference_never_bind_to_each_other() {
        let (dir, seed, image) = mixed_store();
        assert!(seed.close().is_ok());
        let db = Connection::open(&seed.path).unwrap_or_else(|_| panic!("open"));
        let mut old = msg("image", "inline");
        old.parts.push(Part::Image {
            image: attachments::tests::picture(),
            name: None,
        });
        let data = serde_json::to_string(&old).unwrap_or_else(|_| panic!("inline"));
        let layout = serde_json::to_string(&compute_layout_meta(0, &old))
            .unwrap_or_else(|_| panic!("layout"));
        assert!(
            db.execute(
                "UPDATE messages SET id='image',data=?1,layout_meta=?2 WHERE seq=0",
                params![data, layout]
            )
            .is_ok()
        );
        let before = snapshot(&db, "s");
        for mode in ["shared", "degraded", "text"] {
            let a = history_mode(&dir, mode);
            let LiveLoad { mut p, base, .. } =
                a.load_for_live("s").unwrap_or_else(|_| panic!("mixed"));
            assert!(p.window_start_seq == 2 && base.id_floor() == 2 && base.ambiguous("image"));
            assert!(base.floor() == if mode == "text" { 2 } else { 0 });
            assert!(a.load_message("s", "image").is_err());
            let page = a
                .load_display_range("s", 0, 2, 2)
                .unwrap_or_else(|_| panic!("mixed page"));
            assert!(page[0].raw_text().contains("inline") && page[1].raw_text().contains("keep"));
            assert!(page.iter().all(|m| m.prompt_images().is_empty()));
            p.messages.push(msg(mode, "append"));
            assert!(delivered(&a, p, base).is_ok() && snapshot(&db, "s")[1..3] == before[1..3]);
            if mode == "text" {
                assert!(a.check_delete("s").is_err());
            }
            assert!(a.close().is_ok());
        }
        drop(db);
        let a = Store::new(dir.clone());
        let all = a.load("s").unwrap_or_else(|_| panic!("raw mixed"));
        assert!(all.messages[1].image("image:1:0") == Some(&image));
        assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
    }

    fn history_mode(dir: &Path, mode: &str) -> Store {
        if mode == "text" {
            return unleased(dir);
        }
        let marker = dir.join("attachments/.store-id");
        let hidden = dir.join("hidden");
        if mode == "degraded" {
            assert!(std::fs::rename(&marker, &hidden).is_ok());
        }
        let a = Store::new(dir.to_owned());
        assert!(
            a.reference_lease() == Ok(true) && a.attachments().is_err() == (mode == "degraded")
        );
        if mode == "degraded" {
            assert!(std::fs::rename(hidden, marker).is_ok());
        }
        a
    }

    #[test]
    fn frozen_duplicates_allow_only_a_proven_tail() {
        for mode in ["shared", "degraded", "text"] {
            for summary in [None, Some(1)] {
                let dir = tmp();
                legacy(
                    &dir,
                    "s",
                    history(&["x", "c", "x", "history-dup@2"], summary),
                );
                let seed = Store::new(dir.clone());
                assert!(seed.exists("s") && seed.close().is_ok());
                let db = Connection::open(&seed.path).unwrap_or_else(|_| panic!("open"));
                let before = snapshot(&db, "s");
                for round in 0..3 {
                    let a = history_mode(&dir, mode);
                    let LiveLoad {
                        mut p,
                        base,
                        dup_anchor,
                    } = a
                        .load_for_live("s")
                        .unwrap_or_else(|_| panic!("load frozen"));
                    assert!(base.id_floor() == 4 && base.ambiguous("x") && !base.ambiguous("c"));
                    assert!(dup_anchor.is_some_and(|m| m.id == "history-dup@3"));
                    assert!(p.window_start_seq == 4 && p.messages.len() == usize::from(round != 0));
                    let page = a
                        .load_display_range("s", 2, 3, 4)
                        .unwrap_or_else(|_| panic!("alias page"));
                    assert!(
                        page[0].id == "history-dup@2@1" && page[0].raw_text().contains("body-2")
                    );
                    if round == 0 {
                        for append in [Some("next"), None, Some("new")] {
                            if let Some(id) = append {
                                p.messages.push(msg(id, "tail"));
                            } else {
                                p.messages.clear();
                            }
                            assert!(delivered(&a, p.clone(), base.clone()).is_ok());
                            assert!(a.check_text_save(base.clone()).is_ok());
                            assert!(snapshot(&db, "s")[1..5] == before[1..5]);
                        }
                    }
                    assert!(a.load_message("s", "x").is_err());
                    assert!(a.close().is_ok());
                }
                drop(db);
                assert!(std::fs::remove_dir_all(dir).is_ok());
            }
        }
    }

    #[test]
    fn loaded_full_tail_does_not_adopt_a_changed_row() {
        for mode in ["shared", "text"] {
            let dir = tmp();
            legacy(&dir, "s", history(&["a"], None));
            let seed = Store::new(dir.clone());
            assert!(seed.exists("s") && seed.close().is_ok());
            let a = history_mode(&dir, mode);
            let LiveLoad { mut p, base, .. } =
                a.load_for_live("s").unwrap_or_else(|_| panic!("full tail"));
            let db = Connection::open(&a.path).unwrap_or_else(|_| panic!("open"));
            assert!(
                db.execute_batch("UPDATE messages SET data=json_set(data,'$.other',1)")
                    .is_ok()
            );
            let before = snapshot(&db, "s");
            p.messages.push(msg("b", "new"));
            assert!(delivered(&a, p, base).is_err() && snapshot(&db, "s") == before);
            drop(db);
            assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
        }
    }

    // The fixture owns the only deletion right. Use a separate child database
    // for legacy import and lease changes; retire each generation before reuse.
    struct HistoryRoot {
        owner: crate::ops::tests::FixtureHub,
        dir: PathBuf,
        runtime: tokio::runtime::Runtime,
    }

    impl HistoryRoot {
        fn new() -> Self {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap_or_else(|_| panic!("history runtime"));
            let (owner, _) = runtime.block_on(crate::ops::tests::fixture(false));
            let dir = owner.opts.data_dir.join(crate::util::random_hex(32));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            assert!(builder.create(&dir).is_ok() && builder.create(dir.join("sessions")).is_ok());
            Self {
                owner,
                dir,
                runtime,
            }
        }

        fn run(&self, mode: &str, test: impl FnOnce(&Store, &Connection)) {
            use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
            let active = self.owner.task();
            let mut watch = w3_db::arm(&self.dir).expect("history generation");
            let a = history_mode(&self.dir, mode);
            let db =
                Connection::open_with_flags(&a.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
                    .unwrap_or_else(|_| panic!("history connection"));
            let outcome = catch_unwind(AssertUnwindSafe(|| test(&a, &db)));
            let closed = db.close().is_ok();
            let deadline = std::time::Instant::now() + DB_BUSY_TIMEOUT;
            let reply = a.w3_queue_close();
            drop(a);
            let ack =
                reply.is_ok_and(|rx| matches!(w3_db::receive_before(&rx, deadline), Ok(Ok(()))));
            let retired = watch.wait_until(deadline);
            if closed && ack && retired {
                active.reaped();
            }
            if let Err(error) = outcome {
                resume_unwind(error);
            }
            assert!(closed && ack && retired, "history retirement");
        }
    }

    fn verify_rows(rows: &[Vec<SqlValue>], start: u64, expected: &[Message]) {
        assert!(rows.len() == expected.len());
        for (i, (row, m)) in rows.iter().zip(expected).enumerate() {
            let seq = start + i as u64;
            let [
                SqlValue::Integer(n),
                SqlValue::Text(id),
                SqlValue::Integer(time),
                SqlValue::Text(data),
                SqlValue::Text(layout),
            ] = row.as_slice()
            else {
                panic!("row shape")
            };
            assert!(*n == seq as i64 && id == &m.id && *time == m.time);
            assert!(
                serde_json::from_str::<serde_json::Value>(data).ok() == Some(serde_json::json!(m))
            );
            assert!(
                serde_json::from_str::<MessageLayoutMeta>(layout).ok()
                    == Some(compute_layout_meta(seq, m))
            );
        }
    }

    fn committed(a: &Store, db: &Connection, p: &Persisted, base: &Arc<TextBase>) {
        let ticket = a
            .save_checked(p.clone(), base.clone())
            .unwrap_or_else(|_| panic!("enqueue good"));
        assert!(ticket.wait(DB_BUSY_TIMEOUT) == Ok(SaveResult::Committed));
        let rows = snapshot(db, &p.info.id);
        assert!(rows.len() == 1 + p.window_start_seq as usize + p.messages.len());
        verify_rows(
            &rows[1 + p.window_start_seq as usize..],
            p.window_start_seq,
            &p.messages,
        );
    }

    fn finished(parts: Vec<Part>) -> Message {
        Message {
            role: Role::Assistant,
            time_end: Some(2),
            parts,
            ..msg("b", "")
        }
    }

    fn tool(call: &str, name: &str, state: ToolState) -> Part {
        Part::Tool {
            call_id: call.into(),
            name: name.into(),
            state,
            purpose: String::new(),
            input: serde_json::json!({}),
            raw_input: "{}".into(),
            provider_data: None,
            output: state.is_final().then(|| "out".into()),
            meta: None,
            images: vec![],
            time: 1,
            time_end: state.is_final().then_some(2),
            run_at: None,
        }
    }

    fn binding_changes() -> Vec<(Message, Message)> {
        use serde_json::json;
        let mut cases = Vec::new();
        let text = finished(msg("b", "old").parts);
        let done = tool("k", "read", ToolState::Done);
        let running = tool("next", "read", ToolState::Running);
        let change = |m: &Message, f: fn(&mut Message)| {
            let mut new = m.clone();
            f(&mut new);
            (m.clone(), new)
        };
        cases.push((text.clone(), finished(msg("b", "new").parts)));
        cases.push(change(&text, |m| m.time_end = None));
        cases.push(change(&text, |m| m.time_end = Some(3)));
        cases.push(change(&text, |m| m.model = Some(ModelRef::default())));
        cases.push(change(&text, |m| m.agent = Some("other".into())));
        cases.push(change(&text, |m| m.usage = Some(Usage::default())));
        cases.push(change(&text, |m| m.error = Some("other".into())));
        cases.push(change(&text, |m| {
            m.parts.push(tool("c9", "bash", ToolState::Running))
        }));
        cases.push(change(&text, |m| m.parts.clear()));
        cases.push(change(&text, |m| {
            m.parts[0] = Part::Text {
                text: "old".into(),
                time: 2,
            }
        }));
        let mut pair = text.clone();
        pair.parts.push(done.clone());
        cases.push(change(&pair, |m| m.parts.swap(0, 1)));
        cases.push(change(&pair, |m| {
            m.parts[0] = Part::Text {
                text: "new".into(),
                time: 1,
            };
            m.parts[1] = tool("other", "read", ToolState::Done);
        }));
        let reasoning = Part::Reasoning {
            text: "old".into(),
            time: 1,
            time_end: Some(2),
            provider_data: None,
        };
        for (key, value) in [
            ("text", json!("new")),
            ("time", json!(2)),
            ("time_end", json!(3)),
            ("provider_data", json!({"signature":1})),
        ] {
            let mut part = json!(reasoning);
            part[key] = value;
            cases.push((
                finished(vec![reasoning.clone()]),
                finished(vec![
                    serde_json::from_value(part).unwrap_or_else(|_| panic!("reasoning")),
                ]),
            ));
        }
        for state in [
            ToolState::Done,
            ToolState::Error,
            ToolState::Denied,
            ToolState::Cancelled,
        ] {
            let old = tool("k", "read", state);
            for (key, value) in [
                ("call_id", json!("j")),
                ("name", json!("edit")),
                ("purpose", json!("p")),
                ("input", json!({"arg":1})),
                ("raw_input", json!("{ }")),
                ("provider_data", json!([1])),
                ("output", json!("alt")),
                ("meta", json!({"extra":true})),
                ("time", json!(2)),
                ("time_end", json!(3)),
                ("run_at", json!(4)),
                ("state", json!(ToolState::Running)),
                ("images", json!([attachments::tests::picture()])),
            ] {
                let mut part = json!(old);
                part[key] = value;
                cases.push((
                    finished(vec![old.clone()]),
                    finished(vec![
                        serde_json::from_value(part).unwrap_or_else(|_| panic!("tool")),
                    ]),
                ));
            }
        }
        for name in ["create_session", "resume_session"] {
            let mut old = tool("k", name, ToolState::Done);
            if let Part::Tool { meta, .. } = &mut old {
                *meta = Some(json!({"goal_files":["/A"]}));
            }
            for value in [
                json!({"goal_files":["/B"]}),
                json!({"goal_files":["/A"],"extra":1}),
            ] {
                let mut next = old.clone();
                if let Part::Tool { meta, .. } = &mut next {
                    *meta = Some(value);
                }
                cases.push((finished(vec![old.clone()]), finished(vec![next])));
            }
        }
        let mut missing_end = finished(vec![done.clone()]);
        missing_end.time_end = None;
        if let Part::Tool { time_end, .. } = &mut missing_end.parts[0] {
            *time_end = None;
        }
        for old in [missing_end, finished(vec![done, running.clone()])] {
            cases.push(change(&old, |m| {
                if let Part::Tool { output, .. } = &mut m.parts[0] {
                    *output = Some("alt".into());
                }
            }));
        }
        for old in [running, tool("k", "read", ToolState::Streaming)] {
            cases.push(change(&finished(vec![old]), |m| {
                if let Part::Tool { call_id, .. } = &mut m.parts[0] {
                    *call_id = "other".into();
                }
            }));
        }
        cases.push(change(
            &finished(vec![tool("k", "read", ToolState::Running)]),
            |m| {
                m.parts[0] = tool("k", "read", ToolState::Delayed);
            },
        ));
        let mut user = msg("b", "old");
        user.goal_context = Some(GoalInjection {
            text: "goal".into(),
            images: vec![],
        });
        cases.push(change(&user, |m| m.goal_context = None));
        user.parts.push(Part::Image {
            image: attachments::tests::picture(),
            name: None,
        });
        cases.push(change(&user, |m| {
            m.parts.pop();
        }));
        cases
    }

    #[test]
    fn retained_finished_rows_reject_rebinding() {
        use final_probe::{Point as P, arm, expect};
        let mut accepted = 0;
        for mode in ["shared", "degraded", "text"] {
            let root = HistoryRoot::new();
            legacy(&root.dir, "control", vec![msg("c", "control")]);
            let mut cases = Vec::new();
            for (old, new) in binding_changes() {
                assert!(serde_json::json!(old) != serde_json::json!(new) && old.id == new.id);
                for shape in ["same", "truncate", "frozen", "summary"] {
                    let sid = crate::util::random_hex(24);
                    let mut initial = match shape {
                        "frozen" => vec![msg("x", "same"), msg("x", "same"), msg("a", "first")],
                        "truncate" => vec![msg("a", "first")],
                        _ => vec![],
                    };
                    initial.push(old.clone());
                    legacy(&root.dir, &sid, initial.clone());
                    let mut draft = vec![new.clone()];
                    if shape == "summary" {
                        draft.insert(0, history(&["summary"], Some(0)).remove(0));
                    }
                    cases.push((sid, initial, draft));
                }
            }
            root.run("shared", |a, _| assert!(a.exists("control")));
            root.run(mode, |a, db| {
                assert!(a.load("control").is_ok());
                for (sid, initial, draft) in &cases {
                    let before = snapshot(db, sid);
                    verify_rows(&before[1..], 0, initial);
                    let LiveLoad { mut p, base, .. } =
                        a.load_for_live(sid).unwrap_or_else(|_| panic!("old base"));
                    let w = if initial.len() == 4 { 2 } else { 0 };
                    assert!(p.window_start_seq == w && base.id_floor() == w && !base.conflicted());
                    assert!(base.floor() == if mode == "text" { w } else { 0 });
                    assert!(
                        serde_json::json!(p.messages) == serde_json::json!(&initial[w as usize..])
                    );
                    p.messages = draft.clone();
                    {
                        let cleanup = arm(&a.path, sid, P::AfterCleanup);
                        // Only Shared retains the probe's control entry across commands.
                        // TextOnly clears the entire cache and must never reach Staged.
                        if mode != "text" {
                            expect(sid, P::AfterCleanup, None, cases.len() + 1, false);
                        }
                        let stage = arm(&a.path, sid, P::Staged);
                        let answered = arm(&a.path, sid, P::Answered);
                        let ticket = a
                            .save_checked(p.clone(), base.clone())
                            .unwrap_or_else(|_| panic!("enqueue draft"));
                        // Don't let a waiter timeout cause the very conflict under test.
                        assert!(answered.reached(DB_BUSY_TIMEOUT));
                        let receipt = ticket.wait(DB_BUSY_TIMEOUT);
                        let after = snapshot(db, sid);
                        if receipt == Ok(SaveResult::Committed) {
                            verify_rows(&after[1 + w as usize..], w, draft);
                            assert!(after != before);
                            accepted += 1;
                            continue;
                        }
                        assert!(receipt.is_err() && base.conflicted() && stage.count() == 0);
                        assert!(cleanup.count() == 1 && cleanup.reached(Duration::ZERO));
                        assert!(base.last.lock().unwrap().is_none() && after == before);
                        assert!(a.save_checked(p, base).is_err() && a.flush().is_ok());
                        assert!(answered.count() == 1 && snapshot(db, sid) == before);
                    }
                    let LiveLoad { p, base, .. } = a
                        .load_for_live(sid)
                        .unwrap_or_else(|_| panic!("fresh reader"));
                    assert!(
                        serde_json::json!(p.messages) == serde_json::json!(&initial[w as usize..])
                    );
                    committed(a, db, &p, &base);
                }
            });
        }
        assert_eq!(accepted, 0, "retained drafts committed");
    }

    #[test]
    fn retained_rows_allow_real_progress() {
        use ToolState::*;
        use serde_json::json;
        let mut moved_edits = 0;
        for mode in ["shared", "degraded", "text"] {
            let root = HistoryRoot::new();
            let mut empty = finished(vec![]);
            empty.time_end = None;
            legacy(&root.dir, "main", vec![msg("u", "start"), empty]);
            let old = finished(msg("b", "old").parts);
            legacy(
                &root.dir,
                "move",
                vec![msg("x", "x"), msg("x", "x"), msg("a", "a"), old.clone()],
            );
            legacy(&root.dir, "edit", vec![old.clone()]);
            root.run("shared", |a, _| assert!(a.exists("main")));
            let mut expected = Vec::new();
            root.run(mode, |a, db| {
                let LiveLoad { mut p, base, .. } =
                    a.load_for_live("main").unwrap_or_else(|_| panic!("open"));
                let save = |p: &Persisted| committed(a, db, p, &base);
                save(&p);
                let goal = GoalInjection {
                    text: "goal".into(),
                    images: vec![],
                };
                p.messages[0].goal_context = Some(goal.clone());
                p.messages[1].parts = vec![
                    Part::Text {
                        text: "delta".into(),
                        time: 1,
                    },
                    Part::Reasoning {
                        text: "start".into(),
                        time: 1,
                        time_end: None,
                        provider_data: None,
                    },
                    tool("temporary", "create_session", Streaming),
                ];
                save(&p);
                p.messages[1] = finished(vec![
                    Part::Text {
                        text: "final".into(),
                        time: 1,
                    },
                    Part::Reasoning {
                        text: "end".into(),
                        time: 1,
                        time_end: Some(2),
                        provider_data: Some(json!(1)),
                    },
                    tool("first", "create_session", Streaming),
                    tool("second", "read", Streaming),
                ]);
                p.messages[1].usage = Some(Usage::default());
                save(&p);
                for next in [AwaitingPermission, Delayed, Running, Running, Done] {
                    if let Part::Tool {
                        state,
                        time,
                        run_at,
                        time_end,
                        output,
                        meta,
                        ..
                    } = &mut p.messages[1].parts[2]
                    {
                        *run_at = (next == Delayed).then_some(3);
                        if next == Running {
                            if *state == Running {
                                *meta = Some(json!({"progress":1}));
                            } else {
                                *time = 3;
                            }
                        } else if next == Done {
                            *time_end = Some(4);
                            *output = Some("ok".into());
                            *meta = Some(json!({"goal_files":["/A"]}));
                        }
                        *state = next;
                    }
                    save(&p);
                }
                // Skip permission/delay on the second call. Preserve the entire first result.
                p.messages[1].parts[3] = tool("second", "read", Running);
                save(&p);
                if mode == "text" {
                    assert!(crate::session::cancel_unfinished(
                        &mut p.messages,
                        crate::engine::CANCELLED_OUTPUT,
                        None
                    ));
                } else {
                    let mut done = tool("second", "read", Done);
                    if let Part::Tool { images, .. } = &mut done {
                        images.push(attachments::tests::picture());
                    }
                    p.messages[1].parts[3] = done;
                }
                save(&p);
                p.messages[1].error = Some("Aborted".into());
                save(&p);
                p.messages
                    .insert(1, history(&["summary"], Some(0)).remove(0));
                save(&p);
                p.messages[1].goal_context = Some(goal);
                save(&p);
                let mut partial = finished(vec![
                    Part::Text {
                        text: "partial".into(),
                        time: 1,
                    },
                    tool("pending", "read", Streaming),
                ]);
                partial.id = "partial".into();
                partial.time_end = None;
                p.messages.push(partial);
                save(&p);
                p.messages[3].parts.pop();
                p.messages[3].time_end = Some(3);
                p.messages[3].error = Some("Aborted".into());
                save(&p);
                p.messages.pop();
                save(&p);
                let mut retry = finished(vec![tool("retry", "read", Streaming)]);
                retry.id = "retry".into();
                retry.time_end = None;
                p.messages.push(retry);
                save(&p);
                let mut answer = old.clone();
                answer.id = "fresh".into();
                p.messages[3] = answer;
                save(&p);
                p.messages.push(msg("queued", "tail"));
                save(&p);
                expected = p.messages[1..].to_vec();

                let LiveLoad { mut p, base, .. } =
                    a.load_for_live("move").unwrap_or_else(|_| panic!("move"));
                assert!(p.window_start_seq == 2);
                let prefix = snapshot(db, "move");
                p.messages.remove(0);
                committed(a, db, &p, &base);
                p.messages.clear();
                committed(a, db, &p, &base);
                assert!(snapshot(db, "move")[1..] == prefix[1..3]);

                if mode != "text" {
                    let mut edit = a.load("edit").unwrap_or_else(|_| panic!("editor"));
                    edit.messages[0] = finished(msg("b", "new").parts);
                    a.save(edit.clone());
                    assert!(a.flush().is_ok());
                    verify_rows(&snapshot(db, "edit")[1..], 0, &edit.messages);
                    for data in ["AQ==", "Ag=="] {
                        edit.messages[0].parts.truncate(1);
                        edit.messages[0].parts.push(Part::Image {
                            image: ImageData::new("image/png", data),
                            name: None,
                        });
                        a.save(edit.clone());
                        assert!(a.flush().is_ok());
                        verify_rows(&snapshot(db, "edit")[1..], 0, &edit.messages);
                    }
                    let before = snapshot(db, "edit");
                    edit.messages[0].parts[0] = Part::Text {
                        text: "old".into(),
                        time: 1,
                    };
                    edit.messages.insert(0, msg("a", "first"));
                    a.save(edit.clone());
                    assert!(a.flush().is_ok());
                    let after = snapshot(db, "edit");
                    if after != before {
                        verify_rows(&after[1..], 0, &edit.messages);
                        moved_edits += 1;
                    }
                }
            });
            root.run(mode, |a, db| {
                let LiveLoad { mut p, base, .. } =
                    a.load_for_live("main").unwrap_or_else(|_| panic!("reopen"));
                assert!(p.window_start_seq == 1 && json!(p.messages) == json!(expected));
                p.messages.push(msg("after", "append"));
                committed(a, db, &p, &base);
            });
        }
        assert_eq!(moved_edits, 0, "bare edit moved and rebound a row");
    }

    #[test]
    fn retained_ids_move_with_summaries_but_never_rebind() {
        for mode in ["shared", "degraded", "text"] {
            let dir = tmp();
            let mut initial = history(&["x", "x", "a", "b"], None);
            for m in &mut initial[2..] {
                m.parts.push(Part::Image {
                    image: attachments::tests::picture(),
                    name: None,
                });
            }
            legacy(&dir, "s", initial);
            let seed = Store::new(dir.clone());
            assert!(seed.exists("s") && seed.close().is_ok());
            let a = history_mode(&dir, mode);
            let db = Connection::open(&a.path).unwrap_or_else(|_| panic!("open"));
            let LiveLoad { mut p, base, .. } =
                a.load_for_live("s").unwrap_or_else(|_| panic!("load"));
            let mut summary = msg("summary", "context");
            summary.source = MessageSource::Compaction;
            p.messages.insert(0, summary);
            assert!(delivered(&a, p.clone(), base.clone()).is_ok());
            assert!(delivered(&a, p, base).is_ok());
            let before = snapshot(&db, "s");
            for case in ["old slot", "truncated", "order", "time", "source"] {
                let LiveLoad { mut p, base, .. } =
                    a.load_for_live("s").unwrap_or_else(|_| panic!("reload"));
                match case {
                    "old slot" => assert!(p.messages[1].parts.pop().is_some()),
                    "truncated" => {
                        p.messages.truncate(1);
                        p.messages.push(msg("b", "queue"));
                    }
                    "order" => p.messages.swap(1, 2),
                    "time" => p.messages[1].time += 1,
                    _ => p.messages[1].source = MessageSource::Shell,
                }
                assert!(delivered(&a, p, base).is_err() && snapshot(&db, "s") == before);
            }
            drop(db);
            assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
        }
    }

    #[test]
    fn frozen_history_rejects_tampering_and_collisions() {
        for mode in ["shared", "degraded", "text"] {
            for change in [
                "DELETE FROM sessions",
                "DELETE FROM messages WHERE seq=0",
                "DELETE FROM messages WHERE seq=1",
                "DELETE FROM messages WHERE seq=2",
                "UPDATE messages SET id='z' WHERE seq=1",
                "UPDATE messages SET data=replace(data,'body-0','body-Z') WHERE seq=0",
                "UPDATE messages SET layout_meta=replace(layout_meta,'human','other') WHERE seq=0",
                "UPDATE messages SET time=8 WHERE seq=0",
                "UPDATE messages SET seq=7 WHERE seq=0; UPDATE messages SET seq=0 WHERE seq=1;
                 UPDATE messages SET seq=1 WHERE seq=7",
                "CREATE TRIGGER change_prefix AFTER INSERT ON messages BEGIN
                 UPDATE messages SET time=9 WHERE seq=0; END",
                "CREATE TRIGGER change_tail AFTER INSERT ON messages BEGIN
                 UPDATE messages SET data=replace(data,'keep','gone') WHERE seq=NEW.seq; END",
                "window",
                "prefix",
                "queue",
                "twins",
            ] {
                let dir = tmp();
                legacy(&dir, "s", history(&["x", "c", "x", "t"], Some(1)));
                let seed = Store::new(dir.clone());
                assert!(seed.exists("s") && seed.close().is_ok());
                let a = history_mode(&dir, mode);
                let db = Connection::open(&a.path).unwrap_or_else(|_| panic!("open"));
                let LiveLoad { mut p, base, .. } = a
                    .load_for_live("s")
                    .unwrap_or_else(|_| panic!("load frozen"));
                p.messages.push(msg("draft", "keep"));
                match change {
                    "window" => p.window_start_seq = 2,
                    "prefix" => p.messages.push(msg("x", "new")),
                    "queue" => p.messages.push(msg("c", "queued")),
                    "twins" => p.messages.push(msg("draft", "two")),
                    sql => assert!(db.execute_batch(sql).is_ok()),
                }
                let before = snapshot(&db, "s");
                assert!(delivered(&a, p.clone(), base.clone()).is_err() && base.conflicted());
                assert!(a.check_text_save(base).is_err() && p.messages[1].raw_text() == "keep");
                assert!(snapshot(&db, "s") == before);
                drop(db);
                assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
            }
        }
    }

    fn raw_case(case: &str, compact: bool, text: bool, ordinary: bool) -> bool {
        let dir = tmp();
        let a = Store::new(dir.clone());
        let mut tail = msg("tail", "one");
        tail.role = Role::Assistant; // Live prompt text, unlike streaming output, is immutable.
        let mut first = msg("first", "old");
        if !text {
            first.parts.push(Part::Image {
                image: ImageData::new("image/png", "aGlzdG9yeQ=="),
                name: None,
            });
        }
        let mut middle = msg("middle", "summary");
        if compact {
            middle.source = MessageSource::Compaction;
        }
        a.save(persisted("s", "/", 1, vec![first, middle, tail.clone()]));
        assert!(a.exists("s"));
        let a = if text {
            a.close().unwrap();
            unleased(&dir)
        } else {
            a
        };
        assert!(a.reference_lease().unwrap() != text);
        let db = Connection::open(&a.path).unwrap();
        let repair = matches!(case, "layout" | "both" | "guard" | "tamper");
        let null = matches!(case, "null" | "both" | "guard");
        db.execute_batch(
            "UPDATE sessions SET info='  '||json_set(info,'$.future',11),
            extra=' {\"future\":42} ', stashed_resume='{}';",
        )
        .unwrap();
        if null {
            db.execute_batch("UPDATE sessions SET extra=NULL").unwrap();
        }
        if !text {
            db.execute_batch(
                "UPDATE messages SET time=NULL,
                data='  '||json_set(data,'$.future',12,'$.parts[0].future',43)||' ',
                layout_meta=json_set(layout_meta,'$.future',15);",
            )
            .unwrap();
        }
        if repair {
            db.execute_batch(
                "UPDATE messages SET layout_meta=json_remove(layout_meta,'$.parts') WHERE seq=2",
            )
            .unwrap();
        }
        match case {
            "guard" => db.execute_batch("CREATE TRIGGER protect BEFORE UPDATE OF id,time,data ON messages
                BEGIN SELECT RAISE(ABORT,'data'); END;
                CREATE TRIGGER flags BEFORE UPDATE OF extra ON sessions BEGIN SELECT RAISE(ABORT,'extra'); END").unwrap(),
            "tamper" => db.execute_batch("CREATE TRIGGER drift AFTER UPDATE OF layout_meta ON messages
                BEGIN UPDATE messages SET data=json_set(data,'$.future',77) WHERE seq=NEW.seq; END").unwrap(),
            "time" => db.execute_batch("UPDATE messages SET time=9 WHERE seq=2").unwrap(),
            "role" => db.execute_batch("UPDATE messages SET layout_meta=json_set(layout_meta,'$.role','user') WHERE seq=2").unwrap(),
            "source" => db.execute_batch("UPDATE messages SET layout_meta=json_set(layout_meta,'$.source_kind','peer') WHERE seq=2").unwrap(),
            _ => {}
        }
        let mut expected = snapshot(&db, "s");
        let ok = if matches!(case, "time" | "role" | "source") {
            assert!(a.load_for_live("s").is_err());
            let p = a.load("s").unwrap();
            delivered(&a, p, TextBase::fresh()).is_err() && snapshot(&db, "s") == expected
        } else {
            let LiveLoad { mut p, base, .. } = a.load_for_live("s").unwrap();
            assert_eq!(p.window_start_seq, u64::from(compact));
            if case == "both" {
                let plan = |draft: &Persisted| {
                    let mut ops = Vec::new();
                    shared_rows(&db, "s", Some(draft), |seq, m, op, row| {
                        ensure(
                            seq == draft.window_start_seq + ops.len() as u64
                                && seq == row.get::<_, u64>(0)?
                                && m.id == row.get::<_, String>(1)?,
                        )?;
                        ops.push(op);
                        Ok(())
                    })
                    .unwrap();
                    ops
                };
                let mut expected_ops = vec![Some(TailOp::Keep); p.messages.len()];
                let idx = expected_ops.len() - 1;
                expected_ops[idx] = Some(TailOp::LayoutOnly);
                assert!(plan(&p) == expected_ops);
                let mut draft = p.clone();
                draft.messages[idx].parts[0] = Part::Text {
                    text: "six".into(),
                    time: 1,
                };
                expected_ops[idx] = Some(TailOp::Replace);
                assert!(plan(&draft) == expected_ops);
                draft.messages.pop();
                expected_ops[idx] = None;
                assert!(plan(&draft) == expected_ops);
            }
            if case != "keep" {
                p.info.title = "new".into();
                p.info.closed_at = Some(17);
            }
            if case == "tamper" {
                delivered(&a, p, base.clone()).is_err()
                    && base.conflicted()
                    && snapshot(&db, "s") == expected
            } else {
                if case != "keep" {
                    expected[0][1] = serde_json::to_string(&p.info).unwrap().into();
                    expected[0][3] = p.info.title.clone().into();
                    expected[0][10] = 17i64.into();
                }
                let layout = compute_layout_meta(2, &tail);
                if repair {
                    expected[3][4] = serde_json::to_string(&layout).unwrap().into();
                }
                if ordinary {
                    assert!(
                        a.save_live(p.clone(), base.clone())
                            && a.check_text_save(base.clone()).is_ok()
                    );
                } else {
                    let wait = a.save_checked(p.clone(), base.clone()).unwrap();
                    assert!(matches!(
                        wait.wait(DB_BUSY_TIMEOUT),
                        Ok(SaveResult::Committed)
                    ));
                }
                let kept = snapshot(&db, "s") == expected;
                db.execute_batch(
                    "CREATE TRIGGER stable BEFORE UPDATE OF layout_meta ON messages
                    BEGIN SELECT RAISE(ABORT,'layout'); END",
                )
                .unwrap();
                assert!(delivered(&a, p.clone(), base.clone()).is_ok());
                let stable = snapshot(&db, "s") == expected;
                if case == "both" || (case == "null" && text) {
                    db.execute_batch("DROP TRIGGER stable").unwrap();
                    p.reported = true;
                    let last = p.messages.last_mut().unwrap();
                    last.parts[0] = Part::Text {
                        text: "six".into(),
                        time: 1,
                    };
                    assert!(compute_layout_meta(2, last) == layout);
                    expected[0][7] = serde_json::to_string(&Extra {
                        reported: true,
                        ..Default::default()
                    })
                    .unwrap()
                    .into();
                    expected[3][2] = last.time.into();
                    expected[3][3] = serde_json::to_string(last).unwrap().into();
                    assert!(delivered(&a, p, base).is_ok() && snapshot(&db, "s") == expected);
                }
                kept && stable
            }
        };
        drop(db);
        assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
        ok
    }

    #[test]
    fn shared_layout_repair_preserves_raw_columns() {
        // Run both unguarded witnesses before checking either verdict.
        let layout = raw_case("layout", false, false, false);
        let extra = raw_case("null", false, false, false);
        assert_eq!((layout, extra), (true, true));
        for compact in [false, true] {
            for ordinary in [false, true] {
                assert!(raw_case("null", compact, true, ordinary));
                for case in ["both", "keep", "guard"] {
                    assert!(raw_case(case, compact, false, ordinary));
                }
            }
            for case in ["tamper", "time", "role", "source"] {
                assert!(raw_case(case, compact, false, false));
            }
        }
    }

    fn child_root(name: &str) -> PathBuf {
        let suffix = name
            .strip_prefix("ref-store-test-")
            .expect("private fixture");
        assert!(suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_hexdigit()));
        let root = crate::ops::tests::scratch_dir();
        let dir = root.join(name);
        assert!(
            dir.canonicalize()
                .is_ok_and(|d| d.parent() == root.canonicalize().ok().as_deref())
        );
        dir
    }

    fn delete_elsewhere(dir: &Path, orphan: bool) {
        use std::process::{Command, Stdio};
        assert!(std::env::var_os("REF_DUMP_REQUESTS").is_none());
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert!(dir == child_root(name));
        let action = if orphan { "orphan" } else { "delete" };
        let ack = dir.join("child-done");
        assert!(!ack.exists());
        let mut child =
            Command::new(std::env::current_exe().unwrap_or_else(|_| panic!("test binary")))
                .args([
                    "--exact",
                    "store::tests::shared_window_requires_its_physical_prefix",
                ])
                .env_remove("REF_DUMP_REQUESTS")
                .env("REF_TEST_WINDOW_CHILD", name)
                .env("REF_TEST_WINDOW_ACTION", action)
                .env("REF_TEST_WINDOW_PARENT", std::process::id().to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap_or_else(|_| panic!("spawn child"));
        let end = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    assert!(status.success());
                    break;
                }
                Ok(None) if std::time::Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("child timeout or wait failure");
                }
            }
        }
        assert!(
            std::fs::read_to_string(ack).is_ok_and(|s| s == format!("{}:{action}", child.id()))
        );
        let db = Connection::open(dir.join(DB_FILE)).unwrap_or_else(|_| panic!("db"));
        assert!(!exists(&db, "s").unwrap());
        assert_eq!(snapshot(&db, "s").len(), if orphan { 3 } else { 0 });
    }

    #[test]
    fn shared_window_requires_its_physical_prefix() {
        if let Ok(name) = std::env::var("REF_TEST_WINDOW_CHILD") {
            assert!(std::env::var_os("REF_DUMP_REQUESTS").is_none());
            let parent: u32 = std::env::var("REF_TEST_WINDOW_PARENT")
                .unwrap()
                .parse()
                .unwrap();
            assert!(parent != std::process::id());
            let action = std::env::var("REF_TEST_WINDOW_ACTION").unwrap();
            let dir = child_root(&name);
            let b = Store::new(dir.clone());
            assert!(b.reference_lease().unwrap() && b.exists("s"));
            match action.as_str() {
                "delete" => assert!(b.delete("s").is_ok()),
                "orphan" => {
                    let mut db = Connection::open(&b.path).unwrap_or_else(|_| panic!("db"));
                    let tx = db.transaction().unwrap();
                    assert!(matches!(
                        tx.execute("DELETE FROM sessions WHERE id='s'", []),
                        Ok(1)
                    ));
                    tx.commit().unwrap();
                }
                _ => panic!("bad child action"),
            }
            assert!(b.close().is_ok());
            use std::io::Write;
            let mut ack =
                std::fs::File::create_new(dir.join("child-done")).unwrap_or_else(|_| panic!("ack"));
            assert!(write!(ack, "{}:{action}", std::process::id()).is_ok());
            return;
        }
        for degraded in [false, true] {
            for case in [
                "deleted", "empty", "force", "head", "hole", "changed", "short", "orphan", "tail",
                "raw",
            ] {
                let (dir, store, image) = mixed_store();
                let mut first = msg("first", "one");
                first.parts.push(Part::Image { image, name: None });
                let mut summary = msg("summary", "summary");
                summary.source = MessageSource::Compaction;
                let full = persisted("s", "/", 2, vec![first, summary, msg("last", "two")]);
                store.save(full.clone());
                store.close().unwrap();
                let marker = dir.join("attachments/.store-id");
                let hidden = dir.join("off");
                if degraded {
                    std::fs::rename(&marker, &hidden).unwrap();
                }
                let a = Store::new(dir.clone());
                assert!(a.reference_lease().unwrap() && a.attachments().is_err() == degraded);
                if degraded {
                    std::fs::rename(hidden, marker).unwrap();
                }
                let db = Connection::open(&a.path).unwrap();
                if case == "empty" {
                    db.execute("UPDATE messages SET data='{' WHERE seq=2", [])
                        .unwrap();
                }
                let LiveLoad { mut p, base, .. } = a.load_for_live("s").unwrap();
                assert_eq!(
                    (p.window_start_seq, p.messages.len()),
                    if case == "empty" { (3, 0) } else { (1, 2) }
                );
                p.force_persist = case == "force";
                let sql = match case {
                    "head" => "DELETE FROM messages WHERE seq=0",
                    "hole" => "DELETE FROM messages WHERE seq=1",
                    "short" => "DELETE FROM messages WHERE seq>=1",
                    "orphan" => "DELETE FROM sessions",
                    "changed" => {
                        "UPDATE messages SET data=json_set(data,'$.parts[0].text','changed') WHERE seq=0"
                    }
                    "tail" => {
                        "UPDATE messages SET data=json_set(data,'$.parts[0].text','six') WHERE seq=2"
                    }
                    "raw" => "UPDATE messages SET data=json_set(data,'$.future',42) WHERE seq=2",
                    _ => {
                        delete_elsewhere(&dir, false);
                        ""
                    }
                };
                db.execute_batch(sql).unwrap();
                if matches!(case, "changed" | "tail" | "raw") {
                    a.load("s").unwrap();
                }
                let before = snapshot(&db, "s");
                assert!(delivered(&a, p, base.clone()).is_err() && base.conflicted());
                assert!(delivered(&a, full, base).is_err());
                assert!(snapshot(&db, "s") == before);
                drop(db);
                a.close().unwrap();
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[test]
    fn shared_exists_and_write_are_one_transaction() {
        use final_probe::{Point as P, arm, pause};
        for narrow_first in [false, true] {
            let dir = tmp();
            let a = Store::new(dir.clone());
            let mut summary = msg("summary", "summary");
            summary.source = MessageSource::Compaction;
            let wide = persisted("s", "/", 1, vec![msg("a", "one"), summary, msg("b", "two")]);
            // A base published at W=0 really can recover a deleted parent. A base
            // loaded at W>0 cannot, independently of any earlier failed command.
            let base = TextBase::fresh();
            delivered(&a, wide.clone(), base.clone()).unwrap();
            let narrow = a.load_for_live("s").unwrap().p;
            assert_eq!(narrow.window_start_seq, 1);
            let db = Connection::open(&a.path).unwrap();
            let original = snapshot(&db, "s");
            db.execute_batch("BEGIN IMMEDIATE; DELETE FROM messages; DELETE FROM sessions; COMMIT")
                .unwrap();
            let gate = pause(&a.path, "", P::FirstReceived);
            let batch = arm(&a.path, "s", P::Batch);
            let live = arm(&a.path, "s", P::LiveStart);
            let checked = arm(&a.path, "s", P::CheckedStart);
            let committed = arm(&a.path, "s", P::Committed);
            let (tx, rx) = mpsc::channel();
            assert!(a.tx.send(Cmd::ReferenceLease(tx)).is_ok());
            assert!(gate.reached(DB_BUSY_TIMEOUT));
            if narrow_first {
                assert!(a.save_live(narrow, base.clone()));
            }
            assert!(a.save_live(wide.clone(), base.clone()));
            let wait = a.save_checked(wide, base.clone()).unwrap();
            assert!(!base.conflicted() && live.count() == 0);
            gate.release();
            assert!(matches!(rx.recv_timeout(DB_BUSY_TIMEOUT), Ok(Ok(true))));
            let result = wait.wait(DB_BUSY_TIMEOUT);
            assert_eq!(
                (live.count(), checked.count()),
                (1 + usize::from(narrow_first), 1)
            );
            if narrow_first {
                assert!(batch.count() == 1 && committed.count() == 0);
                assert!(result.is_err() && base.conflicted() && snapshot(&db, "s").is_empty());
            } else {
                assert!(matches!(result, Ok(SaveResult::Committed)) && !base.conflicted());
                assert!(snapshot(&db, "s") == original);
            }
            drop(db);
            a.close().unwrap();
            assert!(std::fs::remove_dir_all(dir).is_ok());
        }
        for append in [false, true] {
            let dir = tmp();
            let sid = crate::util::random_hex(24);
            let a = Store::new(dir.clone());
            assert!(a.reference_lease().unwrap());
            let mut p = persisted(&sid, "/", 1, vec![msg("a", "one")]);
            a.save(p.clone());
            let base = a.load_for_live(&sid).unwrap().base;
            let db = Connection::open(&a.path).unwrap();
            db.busy_timeout(Duration::ZERO).unwrap();
            if append {
                p.messages.push(msg("b", "two"));
            } else {
                p.info.title = "new".into();
            }
            let (ready, paused) = mpsc::sync_channel(1);
            let (go, resume) = mpsc::sync_channel(1);
            PAUSES.lock().unwrap().insert(sid.clone(), (ready, resume));
            a.save_live(p.clone(), base.clone());
            paused.recv_timeout(DB_BUSY_TIMEOUT).unwrap();
            let begin = db.execute_batch("BEGIN IMMEDIATE");
            if begin.is_ok() {
                db.execute_batch("DELETE FROM messages; DELETE FROM sessions; COMMIT")
                    .unwrap();
            }
            go.send(()).unwrap();
            let result = a.check_text_save(base.clone());
            assert!(
                matches!(begin, Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy))
            );
            result.unwrap();
            let saved = a.load_for_live(&sid).unwrap().p;
            assert!(saved.info == p.info && saved.messages.len() == p.messages.len());
            db.execute_batch("BEGIN IMMEDIATE; DELETE FROM messages; DELETE FROM sessions; COMMIT")
                .unwrap();
            delivered(&a, p.clone(), base.clone()).unwrap();
            assert_eq!(a.total_history_sessions(&[]), Some(1));
            let before = snapshot(&db, &sid);
            db.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT,'stop'); END").unwrap();
            p.info.title = "fail".into();
            p.messages.push(msg("third", "abort"));
            assert!(delivered(&a, p, base.clone()).is_err() && base.conflicted());
            assert!(before == snapshot(&db, &sid));
            assert_eq!(a.total_history_sessions(&[]), Some(1));
            drop(db);
            a.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
        let base = TextBase::fresh();
        let p = persisted("s", "/", 1, vec![msg("a", "a")]);
        let mut narrow = p.clone();
        narrow.window_start_seq = 1;
        assert_eq!(
            superseded_saves(&[
                Cmd::SaveLive(Box::new(narrow), base.clone(), vec![]),
                Cmd::SaveLive(Box::new(p), base, vec![])
            ]),
            [false, false]
        );
    }

    #[test]
    fn checked_save_requires_actual_delivery() {
        use final_probe::{Point as P, arm, expect, pause};
        let dir = tmp();
        let a = Store::new(dir.clone());
        a.save(persisted("control", "/", 1, vec![msg("a", "one")]));
        assert!(a.reference_lease().unwrap() && a.exists("control"));
        let db = Connection::open(&a.path).unwrap();
        let sid = crate::util::random_hex(24);
        let p = persisted(&sid, "/", 1, vec![msg("a", "one"), msg("b", "two")]);
        let cached = || Cached {
            info: hash_json(&(&p.info, &Extra::default())),
            window_start_seq: 0,
            msgs: p.messages.iter().map(hash_json).collect(),
        };
        let watch = |point, entry, n, last| {
            let gate = arm(&a.path, &sid, point);
            expect(&sid, point, entry, n, last);
            gate
        };
        let last = |base: &TextBase| {
            base.last
                .lock()
                .unwrap()
                .as_ref()
                .map(|l| (l.sid.clone(), l.result, l.shared_parent))
        };
        db.execute_batch(
            "CREATE TRIGGER partial BEFORE INSERT ON messages WHEN NEW.seq=1
            AND EXISTS(SELECT 1 FROM sessions WHERE id=NEW.session_id)
            AND EXISTS(SELECT 1 FROM messages WHERE session_id=NEW.session_id AND seq=0)
            BEGIN SELECT RAISE(ABORT,'probe-abort'); END",
        )
        .unwrap();
        {
            let gates = [
                arm(&a.path, &sid, P::Aborted),
                watch(P::BeforeCleanup, None, 1, false),
                watch(P::AfterCleanup, None, 1, false),
            ];
            let published = arm(&a.path, &sid, P::Committed);
            let base = TextBase::fresh();
            assert!(delivered(&a, p.clone(), base.clone()).is_err() && base.conflicted());
            assert!(
                gates
                    .iter()
                    .all(|g| g.count() == 1 && g.reached(Duration::ZERO))
            );
            assert!(
                published.count() == 0 && last(&base).is_none() && snapshot(&db, &sid).is_empty()
            );
            assert_eq!(a.total_history_sessions(&[]), Some(1));
        }
        db.execute_batch("DROP TRIGGER partial").unwrap();
        let base = TextBase::fresh();
        {
            let gates = [
                watch(P::Staged, None, 1, false),
                watch(P::Committed, None, 1, false),
                watch(P::BeforeCleanup, Some(cached()), 2, true),
                watch(P::AfterCleanup, Some(cached()), 2, true),
            ];
            assert!(delivered(&a, p.clone(), base.clone()).is_ok());
            assert!(
                gates
                    .iter()
                    .all(|g| g.count() == 1 && g.reached(Duration::ZERO))
            );
            assert_eq!(a.total_history_sessions(&[]), Some(2));
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM sessions", [], |r| r
                    .get::<_, usize>(0))
                    .unwrap(),
                2
            );
            let stamp = shared_stamp(&db, &sid).unwrap();
            assert!(
                matches!(&*base.state.lock().unwrap(), TextState::Shared { window: 0, stamp: s } if *s == stamp)
            );
        }
        let old = last(&base);
        assert!(
            old == Some((
                sid.clone(),
                SaveResult::Committed,
                Some(parent_seal(&db, &sid).unwrap())
            ))
        );
        let before = snapshot(&db, &sid);
        let mut draft = p.clone();
        draft.info.title = "new".into();
        draft.messages.push(msg("c", "three"));
        db.execute_batch(
            "CREATE TRIGGER hot BEFORE INSERT ON messages WHEN NEW.seq=2
            BEGIN SELECT RAISE(ABORT,'probe-abort'); END",
        )
        .unwrap();
        {
            let gates = [
                arm(&a.path, &sid, P::Aborted),
                watch(P::BeforeCleanup, Some(cached()), 2, true),
                watch(P::AfterCleanup, None, 2, true),
            ];
            assert!(delivered(&a, draft.clone(), base.clone()).is_err() && base.conflicted());
            assert!(
                gates
                    .iter()
                    .all(|g| g.count() == 1 && g.reached(Duration::ZERO))
            );
            assert!(old == last(&base) && snapshot(&db, &sid) == before);
        }
        db.execute_batch("DROP TRIGGER hot").unwrap();
        {
            let base = a.load_for_live(&sid).unwrap().base;
            let check = pause(&a.path, &sid, P::BeforeCheck);
            let cleared = watch(P::AfterCleanup, None, 2, true);
            let commits = arm(&a.path, &sid, P::Committed);
            let wait = a.save_checked(draft, base.clone()).unwrap();
            assert!(check.reached(DB_BUSY_TIMEOUT));
            assert!(snapshot(&db, &sid) != before && last(&base) != old);
            assert!(matches!(
                db.execute("UPDATE sessions SET title='external' WHERE id=?1", [&sid]),
                Ok(1)
            ));
            check.release();
            assert!(wait.wait(DB_BUSY_TIMEOUT).is_err() && base.conflicted());
            assert!(a.flush().is_ok() && commits.count() == 1 && cleared.reached(Duration::ZERO));
        }
        drop(db);
        assert!(a.close().is_ok() && std::fs::remove_dir_all(dir).is_ok());
        for text in [false, true] {
            let dir = tmp();
            let a = Store::new(dir.clone());
            a.save(persisted("s", "/", 1, vec![msg("a", "one")]));
            a.close().unwrap();
            let a = if text {
                unleased(&dir)
            } else {
                Store::new(dir.clone())
            };
            let loaded = a.load_for_live("s").unwrap().base;
            for base in [TextBase::fresh(), loaded] {
                assert!(a.check_text_save(base.clone()).is_err() && base.conflicted());
            }
            let mut p = persisted("empty", "/", 1, vec![]);
            let b = TextBase::fresh();
            let wait = a.save_checked(p.clone(), b.clone()).unwrap();
            assert_eq!(
                wait.wait(DB_BUSY_TIMEOUT).unwrap(),
                SaveResult::SkippedEmpty
            );
            a.check_text_save(b.clone()).unwrap();
            assert!(!a.exists("empty"));
            p.force_persist = true;
            delivered(&a, p.clone(), b.clone()).unwrap();
            assert!(a.exists("empty"));
            let db = Connection::open(&a.path).unwrap();
            db.execute("UPDATE sessions SET title='external' WHERE id='empty'", [])
                .unwrap();
            assert!(a.check_text_save(b).is_err());
            let other = a.load_for_live("s").unwrap().base;
            assert!(delivered(&a, p.clone(), other).is_err());
            let LiveLoad {
                p: mut draft,
                base: old,
                ..
            } = a.load_for_live("s").unwrap();
            delivered(&a, draft.clone(), old.clone()).unwrap();
            let before = snapshot(&db, "s");
            db.execute_batch("BEGIN IMMEDIATE").unwrap();
            draft.messages.push(msg("b", "pending"));
            let wait = a.save_checked(draft, old.clone()).unwrap();
            assert!(wait.wait(Duration::ZERO).is_err() && old.conflicted());
            db.execute_batch("ROLLBACK").unwrap();
            assert!(a.check_text_save(old).is_err() && snapshot(&db, "s") == before);
            let (tx, rx) = mpsc::channel();
            drop(tx);
            let base = TextBase::fresh();
            let disconnected = SaveWait {
                base: base.clone(),
                rx,
            };
            assert!(disconnected.wait(DB_BUSY_TIMEOUT).is_err() && base.conflicted());
            drop(db);
            a.close().unwrap();
            let b = TextBase::fresh();
            assert!(delivered(&a, p, b.clone()).is_err() && b.conflicted());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn degraded_store_preserves_save_conflicts() {
        for degraded in [false, true] {
            for orphan in [false, true] {
                let (dir, store, image) = mixed_store();
                let key = attachments::Key::parse(&image).unwrap().unwrap();
                let bytes = store.attachments().unwrap().read(&key).unwrap();
                store.close().unwrap();
                let marker = dir.join("attachments/.store-id");
                let hidden = dir.join("off");
                if degraded {
                    assert!(std::fs::rename(&marker, &hidden).is_ok());
                }
                let a = Store::new(dir.clone());
                assert!(a.reference_lease().unwrap() && a.attachments().is_err() == degraded);
                let LiveLoad { p, base, .. } = a.load_for_live("s").unwrap();
                assert_eq!((p.window_start_seq, p.messages.len()), (0, 3));
                let db = Connection::open(&a.path).unwrap();
                let original = snapshot(&db, "s");
                assert_eq!(original.len(), 4);
                if degraded {
                    assert!(std::fs::rename(hidden, marker).is_ok());
                }
                delete_elsewhere(&dir, orphan);
                if orphan {
                    let bare = snapshot(&db, "s");
                    assert!(
                        bare == original[1..]
                            && bare
                                .iter()
                                .enumerate()
                                .all(|(i, r)| r[0] == SqlValue::Integer(i as i64))
                    );
                    assert!(delivered(&a, p, base.clone()).is_err() && base.conflicted());
                    for force in [false, true] {
                        let mut empty = persisted("s", "/", 1, vec![]);
                        empty.force_persist = force;
                        assert!(delivered(&a, empty, TextBase::fresh()).is_err());
                        assert!(snapshot(&db, "s") == bare);
                    }
                } else {
                    assert!(snapshot(&db, "s").is_empty());
                    delivered(&a, p, base).unwrap();
                    assert!(snapshot(&db, "s") == original);
                    assert_eq!(
                        db.query_row("SELECT COUNT(*) FROM sessions", [], |r| r
                            .get::<_, usize>(0))
                            .unwrap(),
                        1
                    );
                    assert_eq!(a.total_history_sessions(&[]), Some(1));
                }
                drop(db);
                a.close().unwrap();
                if !orphan {
                    for _ in 0..2 {
                        let b = Store::new(dir.clone());
                        let p = b.load_for_live("s").unwrap().p;
                        assert_eq!((p.window_start_seq, p.messages.len()), (0, 3));
                        let Part::Image { image, .. } = &p.messages[1].parts[1] else {
                            panic!("missing slot")
                        };
                        let restored = attachments::Key::parse(image).unwrap().unwrap();
                        assert!(
                            restored == key
                                && b.attachments()
                                    .unwrap()
                                    .read(&restored)
                                    .is_ok_and(|b| b == bytes)
                        );
                        b.close().unwrap();
                    }
                }
                assert!(std::fs::remove_dir_all(dir).is_ok());
            }
        }
    }

    fn unleased(dir: &Path) -> Store {
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join(".attachments.lock"))
            .unwrap();
        lock.lock().unwrap();
        let store = Store::new(dir.to_owned());
        assert!(!store.reference_lease().unwrap());
        store
    }

    #[test]
    fn unleased_store_never_revives_references() {
        let (dir, store, image) = mixed_store();
        let m = store.load("s").unwrap().messages[1].clone();
        let stash = |m: Message| {
            serde_json::json!({"kind":{"kind":"none"},"pending_queue":[m]}).to_string()
        };
        let raw = stash(m);
        let parsed: crate::stash::StashedResume = serde_json::from_str(&raw).unwrap();
        let message = &parsed.pending_queue[0];
        assert!(message.role == Role::User && message.source == MessageSource::Human);
        assert!(matches!(&message.parts[1], Part::Image {image, ..}
            if attachments::Key::parse(image).unwrap().is_some()));
        for id in ["s", "stash", "bad", "plain", "inline"] {
            if id != "s" {
                store.save(persisted(id, "/", 1, vec![msg("a", "one")]));
            }
            let mut m = msg("m", "ok");
            let data = match id {
                "plain" => stash(m),
                "inline" => {
                    m.parts.push(Part::Image {
                        image: attachments::tests::picture(),
                        name: None,
                    });
                    stash(m)
                }
                "bad" => "{".into(),
                _ => raw.clone(),
            };
            store.set_stashed_resume(id, Some(data)).unwrap();
        }
        store.close().unwrap();
        let a = unleased(&dir);
        let db = Connection::open(&store.path).unwrap();
        for id in ["bad", "stash"] {
            assert_eq!(a.load_for_live(id).unwrap().base.floor(), 0);
            let before = snapshot(&db, id);
            assert!(a.take_stashed_resume(id).is_err());
            assert!(
                a.set_stashed_resume(id, Some(stash(msg("m", "replace"))))
                    .is_err()
            );
            assert!(a.delete(id).is_err() && snapshot(&db, id) == before);
        }
        for id in ["plain", "inline"] {
            assert!(a.take_stashed_resume(id).unwrap().is_some());
        }
        drop(db);
        assert!(a.take_stashed_resume("s").is_err());
        assert!(a.set_stashed_resume("s", None).is_err());
        assert!(a.check_delete("s").is_err() && a.delete("s").is_err());
        let LiveLoad { mut p, base, .. } = a.load_for_live("s").unwrap();
        assert_eq!(base.floor(), 2);
        assert!(matches!(&p.messages[1].parts[1], Part::Image { image, .. }
            if image.data.is_empty() && image.id.is_none() && image.size.is_none()));
        p.messages.push(msg("new", "append"));
        a.save_live(p.clone(), base.clone());
        a.check_text_save(base.clone()).unwrap();
        let b = Store::new(dir.clone());
        assert!(b.take_stashed_resume("stash").unwrap() == Some(raw));
        assert!(b.take_stashed_resume("stash").unwrap().is_none());
        let saved = b.load("s").unwrap();
        assert_eq!(saved.messages.len(), 4);
        assert!(matches!(&saved.messages[1].parts[1], Part::Image {image: i, ..} if *i == image));
        b.delete("s").unwrap();
        a.save_live(p, base.clone());
        assert!(a.check_text_save(base.clone()).is_err() && base.conflicted());
        assert!(!a.exists("s"));
        b.close().unwrap();
        a.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn text_base_rejects_changed_rows_and_tail() {
        for change in ["key", "unknown", "tail"] {
            let (dir, store, _) = mixed_store();
            let [one, two] = attachments::tests::same_size_pair(&store.attachments().unwrap());
            let mut original = store.load("s").unwrap();
            let slot = |m: &Message| match &m.parts[1] {
                Part::Image { image, .. } => attachments::Key::parse(image).unwrap().unwrap(),
                _ => panic!("image slot"),
            };
            original.messages[1].parts[1] = Part::Image {
                image: one.clone(),
                name: None,
            };
            let old = slot(&original.messages[1]);
            store.save(original);
            store.close().unwrap();
            let db = Connection::open(&store.path).unwrap();
            db.execute("UPDATE messages SET data='{' WHERE seq=0", [])
                .unwrap();
            let a = unleased(&dir);
            let LiveLoad { p, base, .. } = a.load_for_live("s").unwrap();
            assert_eq!((p.window_start_seq, base.floor()), (1, 2));
            match change {
                "key" => {
                    db.execute(
                        "UPDATE messages SET data=json_set(data,'$.parts[1].id',?) WHERE seq=1",
                        [&two.id],
                    )
                    .unwrap();
                    let data: String = db
                        .query_row(
                            "SELECT data FROM messages WHERE seq=1 AND id='image'",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap();
                    let new: Message = serde_json::from_str(&data).unwrap();
                    assert!(
                        new.id == "image"
                            && slot(&new) != old
                            && slot(&new) == attachments::Key::parse(&two).unwrap().unwrap()
                    );
                    assert!(one.mime == two.mime && one.size == two.size);
                }
                "unknown" => {
                    db.execute(
                        "UPDATE messages SET data=json_set(data,'$.unknown',1) WHERE seq=1",
                        [],
                    )
                    .unwrap();
                }
                _ => {
                    db.execute("DELETE FROM messages WHERE seq=2", []).unwrap();
                }
            }
            let before = snapshot(&db, "s");
            let other = a.load_for_live("s").unwrap().p;
            assert!(crate::session::same_handoff_message(
                &p.messages[0],
                &other.messages[0]
            ));
            assert!(delivered(&a, p, base).is_err());
            assert!(before == snapshot(&db, "s"));
            assert_eq!(
                rows(&store.path, "s").len(),
                if change == "tail" { 2 } else { 3 }
            );
            drop(db);
            a.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn strict_undo_range_rejects_holes() {
        let (dir, store, _) = mixed_store();
        let strict = || store.load_messages_range_strict("s", 0, 3);
        let db = Connection::open(&store.path).unwrap();
        db.execute("UPDATE messages SET data='{' WHERE seq=0", [])
            .unwrap();
        let before = strict().unwrap();
        assert_eq!((before.writable_start, before.messages.len()), (1, 2));
        let page = store.load_display_range("s", 0, 2, 3).unwrap();
        assert_eq!(page[0].id, "history-gap@0");
        db.execute("UPDATE messages SET data='[' WHERE seq=0", [])
            .unwrap();
        assert!(before.seal != strict().unwrap().seal);
        db.execute("UPDATE messages SET id='last' WHERE seq=0", [])
            .unwrap();
        assert!(strict().is_err());
        db.execute("DELETE FROM messages WHERE seq=0", []).unwrap();
        assert!(strict().is_err());
        assert!(store.load_for_live("s").is_err());
        drop(db);
        store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn closed_store_cannot_publish() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        assert!(store.attachments().is_ok());
        store.close().unwrap();
        assert!(store.attachments().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wrong_database_rejects_binding() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        let img = store
            .attachments()
            .unwrap()
            .publish(attachments::tests::picture())
            .unwrap();
        let key = attachments::Key::parse(&img).unwrap().unwrap();
        store.close().unwrap();
        let backup = tmp();
        std::fs::rename(&store.path, backup.join(DB_FILE)).unwrap();
        let other = Store::new(dir.clone());
        other.flush().unwrap();
        assert!(other.attachments().is_err());
        other.close().unwrap();
        std::fs::rename(dir.join("attachments"), backup.join("attachments")).unwrap();
        let moved = Store::new(backup.clone());
        assert!(moved.attachments().unwrap().read(&key).is_ok());
        moved.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(backup).unwrap();
    }

    #[test]
    fn lost_depot_never_rebinds() {
        use crate::attachments::{Failure, Key, tests::picture};
        let dir = tmp();
        let root = dir.join("attachments");
        let path = dir.join(DB_FILE);
        let store = Store::new(dir.clone());
        store.close().unwrap();
        // Simulate interruption after persisting the private marker, before
        // committing the initial bound bit. Only the matching marker exists.
        Connection::open(&path)
            .unwrap()
            .execute("UPDATE attachment_store SET bound=0", [])
            .unwrap();
        let store = Store::new(dir.clone());
        let depot = store.attachments().unwrap();
        let image = depot.publish(picture()).unwrap();
        let key = Key::parse(&image).unwrap().unwrap();
        let mut m = msg("m", "preserved");
        m.parts.push(Part::Image { image, name: None });
        m.parts.push(Part::Image {
            image: picture(),
            name: None,
        });
        store.save(persisted("s", "/", 1, vec![m]));
        let marker = root.join(".store-id");
        let hidden = dir.join("hidden-id");
        std::fs::rename(&marker, &hidden).unwrap();
        assert_eq!(depot.read(&key), Err(Failure::Unavailable));
        assert!(depot.publish(picture()).is_err());
        drop(depot);
        store.close().unwrap();
        let store = Store::new(dir.clone());
        assert!(store.attachments().is_err());
        assert!(!marker.exists());
        let p = store.load("s").unwrap();
        assert_eq!(p.messages[0].raw_text(), "preserved");
        assert!(matches!(&p.messages[0].parts[2], Part::Image {image, ..} if image == &picture()));
        store.close().unwrap();
        std::fs::rename(&hidden, &marker).unwrap();
        let saved = dir.join("unmounted");
        #[cfg(unix)]
        {
            let store = Store::new(dir.clone());
            let depot = store.attachments().unwrap();
            std::fs::rename(&root, &saved).unwrap();
            assert_eq!(depot.read(&key), Err(Failure::Unavailable));
            assert!(depot.publish(picture()).is_err());
            store.close().unwrap();
        }
        #[cfg(windows)]
        std::fs::rename(&root, &saved).unwrap();
        let store = Store::new(dir.clone());
        assert!(store.attachments().is_err());
        assert!(!root.exists());
        store.close().unwrap();
        std::fs::create_dir(&root).unwrap();
        let store = Store::new(dir.clone());
        assert!(store.attachments().is_err());
        assert!(!marker.exists());
        store.close().unwrap();
        std::fs::remove_dir(&root).unwrap();
        std::fs::rename(saved, root).unwrap();
        let store = Store::new(dir.clone());
        assert!(store.attachments().unwrap().read(&key).is_ok());
        store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Files this process has open below `dir` (Linux only).
    #[cfg(target_os = "linux")]
    fn open_files_below(dir: &Path) -> Vec<PathBuf> {
        let dir = dir.canonicalize().unwrap();
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok())
            .filter(|target| target.starts_with(&dir))
            .collect()
    }

    #[test]
    fn close_releases_the_database_so_the_directory_can_be_removed() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        store.save(persisted("ses_abc", "/a", 2, vec![msg("m1", "hi")]));
        store.flush().unwrap();
        #[cfg(target_os = "linux")]
        assert!(!open_files_below(&dir).is_empty());

        store.close().unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(open_files_below(&dir), Vec::<PathBuf>::new());
        assert!(
            store.load("ses_abc").is_err(),
            "a closed store serves nothing"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Queued saves "one message" then "no messages" (a session undone to empty) must not
    /// both be dropped: the empty one alone is not stored when the session was never saved.
    #[test]
    fn a_save_that_gives_the_session_its_first_row_is_not_coalesced_away() {
        let save =
            |id: &str, messages: Vec<Message>| Cmd::Save(Box::new(persisted(id, "/", 1, messages)));
        let batch = [
            save("ses_a", vec![msg("m1", "hi")]),
            save("ses_a", vec![]),
            save("ses_b", vec![msg("m1", "hi")]),
            save("ses_b", vec![msg("m1", "hi"), msg("m2", "there")]),
        ];
        // The first save of ses_a creates the row; the two for ses_b are interchangeable.
        assert_eq!(superseded_saves(&batch), [false, false, true, false]);
    }

    #[test]
    fn round_trip_incremental_and_reopen() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        // Empty, never-saved sessions are not stored.
        store.save(persisted("ses_empty", "/", 1, vec![]));
        assert!(!store.exists("ses_empty"));

        let mut p = persisted(
            "ses_abc",
            "/a",
            2,
            vec![msg("m1", "hi"), msg("m2", "there"), msg("m3", "x")],
        );
        p.reported = true;
        p.context_notice = true;
        store.save(p.clone());
        let l = store.load("ses_abc").unwrap();
        assert_eq!(l.info.name, "名前");
        assert!(l.reported && l.context_notice && l.info.must_report);
        assert_eq!(l.messages.len(), 3);
        // Undo: rows beyond the new length are deleted; changed rows rewritten.
        p.messages.truncate(1);
        p.messages[0] = msg("m1", "edited");
        p.context_notice = false;
        store.save(p.clone());
        store.flush().unwrap();
        assert_eq!(rows(&store.path, "ses_abc"), vec![(0, "m1".to_string())]);
        let l = store.load("ses_abc").unwrap();
        assert_eq!(l.messages[0].raw_text(), "edited");
        assert!(!l.context_notice);

        store.save(persisted("ses_b", "/b", 5, vec![msg("x", "y")]));
        let all = store.list();
        assert_eq!(
            all.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["ses_b", "ses_abc"]
        );
        assert_eq!(store.list_for(Some("/a".into()), None, None, None).len(), 1);
        assert_eq!(store.list_for(None, None, None, Some(1)).len(), 1);
        assert!(store.load("../etc").is_err());
        assert!(store.load("ses_nope").is_err());
        store.delete("ses_abc").unwrap();
        assert!(store.delete("ses_abc").is_err());
        assert!(!store.exists("ses_abc"));
        assert!(rows(&store.path, "ses_abc").is_empty());
        drop(store);

        // Reopen: data survives; a fresh process has no cache and rewrites correctly.
        let store = Store::new(dir.clone());
        let mut b = store.load("ses_b").unwrap();
        b.messages.push(msg("z", "new"));
        store.save(b);
        assert_eq!(store.load("ses_b").unwrap().messages.len(), 2);
        let v: i64 = Connection::open(&store.path)
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn imports_legacy_json_once() {
        let dir = tmp();
        let sessions = dir.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let mut p = persisted(
            "ses_old",
            "/old",
            7,
            vec![msg("m1", "old one"), msg("m2", "old two")],
        );
        p.reported = true;
        // Legacy files have no `context_notice` key.
        let mut v = serde_json::to_value(&p).unwrap();
        v.as_object_mut().unwrap().remove("context_notice");
        std::fs::write(sessions.join("ses_old.json"), v.to_string()).unwrap();
        std::fs::write(
            sessions.join("ses_old.meta.json"),
            serde_json::to_string(&p.info).unwrap(),
        )
        .unwrap();
        std::fs::write(sessions.join("ses_bad.json"), "{not json").unwrap();
        let store = Store::new(dir.clone());
        let l = store.load("ses_old").unwrap();
        assert_eq!(l.messages.len(), 2);
        assert!(l.reported);
        assert_eq!(store.list().len(), 1);
        assert!(!sessions.exists());
        assert!(dir.join("sessions.imported/ses_old.json").is_file());
        drop(store);
        let store = Store::new(dir.clone());
        assert_eq!(store.list().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_v1_to_v2_and_backfills_parent() {
        let dir = tmp();
        let db_path = dir.join(DB_FILE);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                     id TEXT PRIMARY KEY,
                     info TEXT NOT NULL,
                     cwd TEXT,
                     title TEXT,
                     name TEXT,
                     created_at INTEGER,
                     updated_at INTEGER,
                     extra TEXT
                 );
                 CREATE INDEX sessions_updated ON sessions(updated_at);
                 CREATE INDEX sessions_cwd ON sessions(cwd, updated_at);
                 CREATE TABLE messages (
                     session_id TEXT NOT NULL,
                     seq INTEGER NOT NULL,
                     id TEXT NOT NULL,
                     time INTEGER,
                     data TEXT NOT NULL,
                     PRIMARY KEY (session_id, seq)
                 );
                 PRAGMA user_version = 1;",
            )
            .unwrap();
            let parent_info = info("ses_parent", "/p", 10);
            let mut child_info = info("ses_child", "/p", 20);
            child_info.parent = Some("ses_parent".into());
            for inf in [&parent_info, &child_info] {
                conn.execute(
                    "INSERT INTO sessions (id, info, cwd, title, name, created_at, updated_at, extra)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        inf.id,
                        serde_json::to_string(inf).unwrap(),
                        inf.cwd,
                        inf.title,
                        inf.name,
                        inf.created_at,
                        inf.updated_at,
                        "{}"
                    ],
                )
                .unwrap();
            }
        }

        let store = Store::new(dir.clone());
        let user = store.list_for(None, Some("user".into()), None, None);
        assert_eq!(
            user.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["ses_parent"]
        );
        let children = store.list_for(None, Some("ses_parent".into()), None, None);
        assert_eq!(
            children.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["ses_child"]
        );
        store.close().unwrap();

        let conn = Connection::open(&db_path).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let parent_col: Option<String> = conn
            .query_row(
                "SELECT parent FROM sessions WHERE id = 'ses_child'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(parent_col.as_deref(), Some("ses_parent"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn filters_by_creator_and_query() {
        let dir = tmp();
        let store = Store::new(dir.clone());

        let mut p1 = persisted("ses_p1", "/proj/a", 10, vec![msg("m1", "x")]);
        p1.info.name = "BossAgent".into();
        p1.info.title = "Main Orchestration".into();

        let mut p2 = persisted("ses_p2", "/proj/b", 20, vec![msg("m2", "x")]);
        p2.info.name = "OtherUser".into();
        p2.info.title = "Docs Cleanup".into();
        p2.info.parent = Some(String::new());

        let mut c1 = persisted("ses_c1", "/proj/a", 30, vec![msg("m3", "x")]);
        c1.info.name = "worker-alpha".into();
        c1.info.title = "Fix Parser Bug".into();
        c1.info.parent = Some("ses_p1".into());

        let mut c2 = persisted("ses_c2", "/proj/b", 40, vec![msg("m4", "x")]);
        c2.info.name = "worker-beta".into();
        c2.info.title = "Write Tests".into();
        c2.info.parent = Some("ses_p1".into());

        let mut c3 = persisted("ses_c3", "/proj/a", 50, vec![msg("m5", "x")]);
        c3.info.name = "helper".into();
        c3.info.title = "Subtask".into();
        c3.info.parent = Some("ses_p2".into());

        for p in [p1, p2, c1, c2, c3] {
            store.save(p);
        }

        let ids =
            |items: Vec<SessionInfo>| -> Vec<String> { items.into_iter().map(|i| i.id).collect() };

        assert_eq!(
            ids(store.list_for(None, Some("  user ".into()), None, None)),
            ["ses_p2", "ses_p1"]
        );
        assert_eq!(
            ids(store.list_for(None, Some("ses_p1".into()), None, None)),
            ["ses_c2", "ses_c1"]
        );
        assert_eq!(
            ids(store.list_for(None, Some("bossagent".into()), None, None)),
            ["ses_c2", "ses_c1"]
        );
        assert_eq!(
            ids(store.list_for(None, Some("   ".into()), Some("  ".into()), None)).len(),
            5
        );

        // Query across title, name, cwd, id, parent, parent.name, parent.title.
        assert_eq!(
            ids(store.list_for(None, None, Some("parser".into()), None)),
            ["ses_c1"]
        );
        assert_eq!(
            ids(store.list_for(None, None, Some("ALPHA".into()), None)),
            ["ses_c1"]
        );
        assert_eq!(
            ids(store.list_for(None, None, Some("/proj/b".into()), None)),
            ["ses_c2", "ses_p2"]
        );
        assert_eq!(
            ids(store.list_for(None, None, Some("ses_c3".into()), None)),
            ["ses_c3"]
        );
        assert_eq!(
            ids(store.list_for(None, None, Some("ses_p2".into()), None)),
            ["ses_c3", "ses_p2"]
        );
        assert_eq!(
            ids(store.list_for(None, None, Some("bossagent".into()), None)),
            ["ses_c2", "ses_c1", "ses_p1"]
        );
        assert_eq!(
            ids(store.list_for(None, None, Some("ORCHESTRATION".into()), None)),
            ["ses_c2", "ses_c1", "ses_p1"]
        );

        // Combined cwd + creator + query + limit.
        assert_eq!(
            ids(store.list_for(
                Some(" /proj/a ".into()),
                Some("bossagent".into()),
                Some("parser".into()),
                None
            )),
            ["ses_c1"]
        );
        assert_eq!(
            ids(store.list_for(
                None,
                Some("bossagent".into()),
                Some("orchestration".into()),
                Some(1)
            )),
            ["ses_c2"]
        );

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_v2_to_v3_backfills_layout_meta_and_fts() {
        let dir = tmp();
        let db_path = dir.join(DB_FILE);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                     id TEXT PRIMARY KEY,
                     info TEXT NOT NULL,
                     cwd TEXT,
                     title TEXT,
                     name TEXT,
                     created_at INTEGER,
                     updated_at INTEGER,
                     extra TEXT,
                     parent TEXT
                 );
                 CREATE INDEX sessions_updated ON sessions(updated_at);
                 CREATE INDEX sessions_cwd ON sessions(cwd, updated_at);
                 CREATE INDEX sessions_parent ON sessions(parent, updated_at);
                 CREATE TABLE messages (
                     session_id TEXT NOT NULL,
                     seq INTEGER NOT NULL,
                     id TEXT NOT NULL,
                     time INTEGER,
                     data TEXT NOT NULL,
                     PRIMARY KEY (session_id, seq)
                 );
                 CREATE INDEX messages_id ON messages(session_id, id);
                 PRAGMA user_version = 2;",
            )
            .unwrap();
            let mut inf = info("ses_v2", "/work/app", 100);
            inf.name = "LegacyV2".into();
            inf.title = "Migrate Trigram Title".into();
            conn.execute(
                "INSERT INTO sessions (id, info, cwd, title, name, created_at, updated_at, extra, parent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    inf.id,
                    serde_json::to_string(&inf).unwrap(),
                    inf.cwd,
                    inf.title,
                    inf.name,
                    inf.created_at,
                    inf.updated_at,
                    "{}",
                    Option::<String>::None
                ],
            )
            .unwrap();
            let m0 = msg(
                "m0",
                "hello\n```rust\nlet x = 1;\n```\n| a | b |\n| - | - |\n| 1 | 2 |",
            );
            conn.execute(
                "INSERT INTO messages (session_id, seq, id, time, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![inf.id, 0i64, m0.id, m0.time, serde_json::to_string(&m0).unwrap()],
            )
            .unwrap();
        }

        let store = Store::new(dir.clone());
        let found = store.list_for(None, None, Some("trigram".into()), None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "ses_v2");
        assert_eq!(store.resolve_id("legacyv2").unwrap(), "ses_v2");
        let _ = store.close();
        {
            let conn = Connection::open(&db_path).unwrap();
            let raw_meta: String = conn
                .query_row(
                    "SELECT layout_meta FROM messages WHERE session_id = 'ses_v2' AND seq = 0",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let meta: ref_proto::MessageLayoutMeta = serde_json::from_str(&raw_meta).unwrap();
            assert_eq!(meta.parts[0].code_blocks, 1);
            assert_eq!(meta.parts[0].code_lines, 1);
            assert_eq!(meta.parts[0].tables, 1);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn heavy_synthetic_data_and_explain_query_plan() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        store.flush().unwrap();
        store.close().unwrap();

        {
            let mut conn = Connection::open(&store.path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            let tx = conn.transaction().unwrap();
            let mut s_stmt = tx
                .prepare(
                    "INSERT INTO sessions (id, info, cwd, title, name, created_at, updated_at, extra, parent)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '{}', ?8)",
                )
                .unwrap();
            for i in 0..10_000usize {
                let id = format!("ses_{i:05}");
                let cwd = format!("/proj/{}", i % 20);
                let name = if i == 42 {
                    "NeedleAgent".to_string()
                } else {
                    format!("worker_{i:05}")
                };
                let title = if i == 7777 {
                    "UniqueNeedleKeyword Investigation".to_string()
                } else {
                    format!("Session task {i}")
                };
                let parent = (i > 0 && i % 5 == 0).then(|| format!("ses_{:05}", i - 1));
                let mut inf = info(&id, &cwd, i as i64);
                inf.name = name.clone();
                inf.title = title.clone();
                inf.parent = parent.clone();
                s_stmt
                    .execute(params![
                        id,
                        serde_json::to_string(&inf).unwrap(),
                        cwd,
                        title,
                        name,
                        1i64,
                        i as i64,
                        parent
                    ])
                    .unwrap();
            }
            drop(s_stmt);

            let mut m_stmt = tx
                .prepare(
                    "INSERT INTO messages (session_id, seq, id, time, data, layout_meta)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .unwrap();
            for seq in 0..5_000usize {
                let mut m = msg(&format!("msg_{seq:04}"), &format!("message body {seq}"));
                if seq == 3500 {
                    m.source = MessageSource::Compaction;
                }
                let data = serde_json::to_string(&m).unwrap();
                let meta = serde_json::to_string(&compute_layout_meta(seq as u64, &m)).unwrap();
                m_stmt
                    .execute(params!["ses_09999", seq as i64, m.id, m.time, data, meta])
                    .unwrap();
            }
            drop(m_stmt);
            tx.commit().unwrap();

            let eqp = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> Vec<String> {
                let mut st = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
                st.query_map(p, |r| r.get::<_, String>(3))
                    .unwrap()
                    .map(|r| r.unwrap())
                    .collect()
            };

            let p_cwd = eqp(
                "SELECT s.info FROM sessions s WHERE s.cwd = ?1 ORDER BY s.updated_at DESC LIMIT 20",
                &[&"/proj/3"],
            );
            assert!(
                p_cwd.iter().any(|d| d.contains("sessions_cwd")),
                "{p_cwd:?}"
            );

            let (w_fts, p_vals) =
                build_session_where(None, None, &[], Some("UniqueNeedleKeyword"), &[]);
            let fts_sql = format!(
                "SELECT s.info FROM sessions s {w_fts} ORDER BY s.updated_at DESC LIMIT 20"
            );
            let mut st = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {fts_sql}"))
                .unwrap();
            let p_fts: Vec<String> = st
                .query_map(params_from_iter(p_vals), |r| r.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            assert!(
                p_fts.iter().any(|d| d.contains("sessions_fts")),
                "{p_fts:?}"
            );
            assert!(
                !p_fts.iter().any(|d| d == "SCAN s" || d == "SCAN sessions"),
                "unexpected full table scan: {p_fts:?}"
            );

            for plan in [
                eqp(HIT_ALL, &[&"ses_09999", &"msg_4200"]),
                eqp(HIT_PREFIX, &[&"ses_09999", &"msg_0123", &3500]),
            ] {
                assert!(plan.iter().any(|d| d.contains("SEARCH")
                    && d.contains("messages_id")
                    && d.contains("AND id=?")));
            }
            let row = eqp(BOUND_ROW, &[&"ses_09999", &4200]);
            assert!(
                row.iter()
                    .any(|d| d.contains("SEARCH") && d.contains("seq=?"))
            );
            for sql in [PAGE_RANGE, PAGE_BEFORE] {
                let plan = eqp(sql, &[&"ses_09999", &1000, &1500]);
                assert!(
                    plan.iter()
                        .any(|d| d.contains("SEARCH") && d.contains("seq<"))
                );
            }

            let p_name = eqp(
                "SELECT id, name FROM sessions WHERE name = ?1 COLLATE NOCASE",
                &[&"needleagent"],
            );
            assert!(
                p_name.iter().any(|d| d.contains("sessions_name_nocase")),
                "{p_name:?}"
            );
        }

        let store = Store::new(dir.clone());
        assert_eq!(store.resolve_id("needleagent").unwrap(), "ses_00042");
        let hits = store.list_for(None, None, Some("UniqueNeedleKeyword".into()), Some(10));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "ses_07777");
        // Short (<3 chars) query fallback works cleanly too.
        assert!(
            !store
                .list_for(None, None, Some("42".into()), Some(5))
                .is_empty()
        );

        let active = store.load_active_window("ses_09999").unwrap();
        assert_eq!(active.window_start_seq, 3500);
        assert_eq!(active.messages.len(), 1500);
        assert_eq!(active.messages[0].id, "msg_3500");

        let single = store
            .load_message("ses_09999", "msg_0123")
            .unwrap()
            .unwrap();
        assert_eq!(single.id, "msg_0123");

        let (before_msgs, s_seq, e_seq) = store
            .load_messages_before("ses_09999", 100, 50, 1 << 20, 3500)
            .unwrap();
        assert_eq!((before_msgs.len(), s_seq, e_seq), (50, 50, 100));

        // Keep the 1500-row normal-window case above. Now isolate nearly all of
        // it and verify the same one-row tail and two strict reads without an ID index.
        let db = Connection::open(&store.path).unwrap_or_else(|_| panic!("open"));
        assert!(
            db.execute_batch(
                "UPDATE messages SET id='dense',data=json_set(data,'$.id','dense'),
            layout_meta=json_set(layout_meta,'$.id','dense')
            WHERE session_id='ses_09999' AND seq>3500 AND seq<4999"
            )
            .is_ok()
        );
        for sql in ["", "DROP INDEX messages_id"] {
            assert!(db.execute_batch(sql).is_ok());
            let loaded = store
                .load_for_live("ses_09999")
                .unwrap_or_else(|_| panic!("dense"));
            assert!(loaded.base.id_floor() == 4999 && loaded.p.messages.len() == 1);
            let read = || {
                store
                    .load_messages_range_strict("ses_09999", 3500, 4999)
                    .unwrap_or_else(|_| panic!("epoch"))
            };
            let first = read();
            assert!(first.writable_start == 4999 && first.seal == read().seal);
            assert!(store.load_bound("ses_09999", "dense", Some(4999)).is_err());
            for limit in [1, 1000] {
                let (page, start, end) = store
                    .load_messages_before("ses_09999", 4999, limit, 1 << 20, 4999)
                    .unwrap_or_else(|_| panic!("dense page"));
                assert!(page.len() == limit && start + limit as u64 == end && end == 4999);
                assert!(
                    page.iter()
                        .enumerate()
                        .all(|(i, m)| m.id == format!("history-dup@{}", start + i as u64))
                );
            }
        }
        drop(db);

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stash_groups_cascade_lock_and_merge() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        store.save(persisted("ses_1", "/a", 10, vec![msg("m1", "a")]));
        store.save(persisted("ses_2", "/a", 20, vec![msg("m2", "b")]));
        store.save(persisted("ses_3", "/a", 30, vec![msg("m3", "c")]));
        store.flush().unwrap();

        let gs = store
            .create_group(
                "grp_1".into(),
                "G1".into(),
                vec!["ses_1".into(), "ses_2".into()],
            )
            .unwrap();
        assert_eq!(gs.len(), 1);
        assert_eq!(gs[0].members.len(), 2);

        let gs = store
            .create_group(
                "grp_2".into(),
                "G2".into(),
                vec!["ses_2".into(), "ses_3".into()],
            )
            .unwrap();
        assert_eq!(gs.len(), 2);

        let gs = store.merge_groups("grp_2".into(), "grp_1".into()).unwrap();
        assert_eq!(gs.len(), 1);
        assert_eq!(
            gs[0]
                .members
                .iter()
                .map(|m| m.0.as_str())
                .collect::<Vec<_>>(),
            ["ses_1", "ses_2", "ses_3"]
        );

        // Deleting a session cascades out of session_group_members.
        assert!(store.delete_session("ses_2").unwrap());
        let gs = store.list_groups_raw().unwrap();
        assert_eq!(
            gs[0]
                .members
                .iter()
                .map(|m| m.0.as_str())
                .collect::<Vec<_>>(),
            ["ses_1", "ses_3"]
        );

        // Restoring members of unlocked group deletes group when last member is restored.
        let gs = store
            .finish_restore_group_member("grp_1".into(), "ses_1".into())
            .unwrap();
        assert_eq!(gs.len(), 1);
        let gs = store
            .finish_restore_group_member("grp_1".into(), "ses_3".into())
            .unwrap();
        assert!(gs.is_empty());

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn corrupt_message_data_and_layout_meta_do_not_break_queries() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        let mut comp = msg("m2", "summary");
        comp.source = MessageSource::Compaction;
        store.save(persisted(
            "ses_corrupt",
            "/a",
            10,
            vec![
                msg("m0", "first human"),
                msg("m1", "second human"),
                comp,
                msg("m3", "latest human"),
            ],
        ));
        store.flush().unwrap();
        store.close().unwrap();

        {
            let conn = Connection::open(&store.path).unwrap();
            // Corrupt `data` on seq 0 and 1, and corrupt `layout_meta` on seq 1, while
            // leaving seq 2 (compaction) and seq 3 (human) intact and setting NULL layout_meta
            // on seq 0.
            conn.execute(
                "UPDATE messages SET data = '{not-json', layout_meta = NULL WHERE session_id = 'ses_corrupt' AND seq = 0",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE messages SET data = '{not-json', layout_meta = '{bad-meta' WHERE session_id = 'ses_corrupt' AND seq = 1",
                [],
            )
            .unwrap();
        }

        let store = Store::new(dir.clone());
        let active = store.load_active_window("ses_corrupt").unwrap();
        assert_eq!(active.window_start_seq, 2);
        assert_eq!(active.messages.len(), 2);
        assert_eq!(active.messages[0].id, "m2");
        assert_eq!(active.messages[1].id, "m3");

        // Queries over corrupt rows must succeed without SQL errors and skip invalid rows.
        assert_eq!(store.compaction_seq_before("ses_corrupt", 3).unwrap(), 2);
        assert_eq!(store.compaction_seq_before("ses_corrupt", 2).unwrap(), 0);
        assert_eq!(
            store.last_human_seq_before("ses_corrupt", 4).unwrap(),
            Some(3)
        );
        assert_eq!(store.last_human_seq_before("ses_corrupt", 2).unwrap(), None);

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_v3_to_v4_and_adds_pinned_at() {
        let dir = tmp();
        let db_path = dir.join(DB_FILE);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                     id TEXT PRIMARY KEY,
                     info TEXT NOT NULL,
                     cwd TEXT,
                     title TEXT,
                     name TEXT,
                     created_at INTEGER,
                     updated_at INTEGER,
                     extra TEXT,
                     parent TEXT,
                     stashed_resume TEXT
                 );
                 CREATE INDEX sessions_updated ON sessions(updated_at DESC);
                 CREATE INDEX sessions_cwd ON sessions(cwd, updated_at DESC);
                 CREATE INDEX sessions_parent ON sessions(parent, updated_at DESC);
                 CREATE INDEX sessions_name_nocase ON sessions(name COLLATE NOCASE);
                 CREATE TABLE messages (
                     session_id TEXT NOT NULL,
                     seq INTEGER NOT NULL,
                     id TEXT NOT NULL,
                     time INTEGER,
                     data TEXT NOT NULL,
                     layout_meta TEXT,
                     PRIMARY KEY (session_id, seq)
                 );
                 CREATE INDEX messages_id ON messages(session_id, id);
                 CREATE VIRTUAL TABLE sessions_fts USING fts5(
                     id UNINDEXED, title, name, cwd, session_id, parent, tokenize='trigram'
                 );
                 CREATE TABLE session_groups (
                     id TEXT PRIMARY KEY,
                     name TEXT NOT NULL,
                     locked INTEGER NOT NULL DEFAULT 0,
                     created_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE session_group_members (
                     group_id TEXT NOT NULL REFERENCES session_groups(id) ON DELETE CASCADE,
                     session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                     position INTEGER NOT NULL,
                     PRIMARY KEY (group_id, session_id)
                 );
                 PRAGMA user_version = 3;",
            )
            .unwrap();
            let inf = info("ses_v3", "/work/app", 100);
            conn.execute(
                "INSERT INTO sessions (id, info, cwd, title, name, created_at, updated_at, extra, parent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    inf.id,
                    serde_json::to_string(&inf).unwrap(),
                    inf.cwd,
                    inf.title,
                    inf.name,
                    inf.created_at,
                    inf.updated_at,
                    "{}",
                    Option::<String>::None
                ],
            )
            .unwrap();
        }

        let store = Store::new(dir.clone());
        let updated = store.set_pinned("ses_v3", Some(42_000)).unwrap().unwrap();
        assert_eq!(updated.pinned_at, Some(42_000));
        let loaded = store.load("ses_v3").unwrap();
        assert_eq!(loaded.info.pinned_at, Some(42_000));
        store.close().unwrap();

        let conn = Connection::open(&db_path).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let pinned_col: Option<i64> = conn
            .query_row(
                "SELECT pinned_at FROM sessions WHERE id = 'ses_v3'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pinned_col, Some(42_000));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn set_pinned_persists_and_orders_pinned_history_first() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        store.save(persisted("ses_old", "/a", 10, vec![msg("m1", "old")]));
        store.save(persisted("ses_mid", "/a", 20, vec![msg("m2", "mid")]));
        store.save(persisted("ses_new", "/a", 30, vec![msg("m3", "new")]));
        store.flush().unwrap();

        assert!(
            store
                .set_pinned("ses_missing", Some(100))
                .unwrap()
                .is_none()
        );

        let p_old = store.set_pinned("ses_old", Some(1000)).unwrap().unwrap();
        assert_eq!(p_old.pinned_at, Some(1000));
        let p_mid = store.set_pinned("ses_mid", Some(2000)).unwrap().unwrap();
        assert_eq!(p_mid.pinned_at, Some(2000));

        let ids =
            |items: Vec<SessionInfo>| -> Vec<String> { items.into_iter().map(|i| i.id).collect() };
        assert_eq!(ids(store.list()), ["ses_mid", "ses_old", "ses_new"]);
        // Pinned sessions stay ahead even when `limit` truncates older entries.
        assert_eq!(
            ids(store.list_for(None, None, None, Some(2))),
            ["ses_mid", "ses_old"]
        );

        // Unpinning restores `updated_at DESC` ordering.
        assert_eq!(
            store
                .set_pinned("ses_old", None)
                .unwrap()
                .unwrap()
                .pinned_at,
            None
        );
        assert_eq!(ids(store.list()), ["ses_mid", "ses_new", "ses_old"]);
        assert_eq!(store.load("ses_old").unwrap().info.pinned_at, None);

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn page_for_excluding_tie_breaks_and_returns_total() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        // Same updated_at = 100 across ses_a, ses_b, ses_c -> deterministic id DESC order.
        store.save(persisted("ses_a", "/a", 100, vec![msg("m1", "alpha")]));
        store.save(persisted("ses_b", "/a", 100, vec![msg("m2", "beta")]));
        store.save(persisted("ses_c", "/a", 100, vec![msg("m3", "gamma")]));
        store.save(persisted("ses_d", "/b", 200, vec![msg("m4", "delta")]));
        store.flush().unwrap();
        store.set_pinned("ses_a", Some(500)).unwrap();

        let ids =
            |items: Vec<SessionInfo>| -> Vec<String> { items.into_iter().map(|i| i.id).collect() };
        // Global order for all: ses_a (pinned), ses_d (200), ses_c (100), ses_b (100).
        let (p0, t0) = store.page_for_excluding(SessionQuery::default(), 2, 0);
        assert_eq!(t0, 4);
        assert_eq!(ids(p0), ["ses_a", "ses_d"]);

        let (p1, t1) = store.page_for_excluding(SessionQuery::default(), 2, 2);
        assert_eq!(t1, 4);
        assert_eq!(ids(p1), ["ses_c", "ses_b"]);

        // Out-of-range offset and zero limit still report total.
        let (empty, t_over) = store.page_for_excluding(SessionQuery::default(), 2, 4);
        assert!(empty.is_empty());
        assert_eq!(t_over, 4);
        let (zero, t_zero) = store.page_for_excluding(SessionQuery::default(), 0, 0);
        assert!(zero.is_empty());
        assert_eq!(t_zero, 4);

        // Filters + exclude_ids apply consistently to both rows and total.
        let (filtered, t_f) = store.page_for_excluding(
            SessionQuery {
                cwd: Some("/a".into()),
                exclude_ids: vec!["ses_b".into()],
                ..Default::default()
            },
            1,
            1,
        );
        assert_eq!(t_f, 2);
        assert_eq!(ids(filtered), ["ses_c"]);

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn resolve_sessions_handles_ids_names_ambiguity_exclude_live_and_many_history() {
        let dir = tmp();
        let store = Store::new(dir.clone());

        // Persist >250 history sessions so queries must hit SQLite indexes rather than any small page.
        for i in 0..260usize {
            let id = format!("ses_hist_{i:03}");
            let mut p = persisted(&id, "/a", i as i64, vec![msg("m0", "hi")]);
            p.info.name = format!("hist-name-{i:03}");
            store.save(p);
        }

        let mut unique = persisted("ses_unique", "/a", 300, vec![msg("m0", "hi")]);
        unique.info.name = "UniqueWorker".into();
        store.save(unique);

        for id in ["ses_dup_1", "ses_dup_2"] {
            let mut dup = persisted(id, "/a", 301, vec![msg("m0", "hi")]);
            dup.info.name = "DupWorker".into();
            store.save(dup);
        }

        // A live session whose old name is still in SQLite must be excluded when resolving by name.
        let mut live_stale = persisted("ses_live_renamed", "/a", 302, vec![msg("m0", "hi")]);
        live_stale.info.name = "StaleLiveName".into();
        store.save(live_stale);

        // A history session and a live session share "SharedName"; excluding the live id lets history resolve uniquely.
        let mut hist_shared = persisted("ses_hist_shared", "/a", 303, vec![msg("m0", "hi")]);
        hist_shared.info.name = "SharedName".into();
        store.save(hist_shared);
        let mut live_shared = persisted("ses_live_shared", "/a", 304, vec![msg("m0", "hi")]);
        live_shared.info.name = "SharedName".into();
        store.save(live_shared);

        store.flush().unwrap();

        assert!(
            store
                .resolve_sessions(&[], HashSet::new())
                .unwrap()
                .is_empty()
        );

        let exclude_live_ids: HashSet<String> = [
            "ses_live_renamed".to_string(),
            "ses_live_shared".to_string(),
        ]
        .into_iter()
        .collect();
        let queries = vec![
            "ses_hist_000".to_string(),
            "ses_hist_259".to_string(),
            "UniqueWorker".to_string(),
            "uniqueworker".to_string(),
            "DupWorker".to_string(),
            "StaleLiveName".to_string(),
            "SharedName".to_string(),
            "ses_missing".to_string(),
        ];
        let res = store.resolve_sessions(&queries, exclude_live_ids).unwrap();
        assert_eq!(
            res.get("ses_hist_000"),
            Some(&Some("ses_hist_000".to_string()))
        );
        assert_eq!(
            res.get("ses_hist_259"),
            Some(&Some("ses_hist_259".to_string()))
        );
        assert_eq!(
            res.get("UniqueWorker"),
            Some(&Some("ses_unique".to_string()))
        );
        assert_eq!(res.get("uniqueworker"), Some(&None));
        assert_eq!(res.get("DupWorker"), Some(&None));
        assert_eq!(res.get("StaleLiveName"), Some(&None));
        assert_eq!(
            res.get("SharedName"),
            Some(&Some("ses_hist_shared".to_string()))
        );
        assert_eq!(res.get("ses_missing"), Some(&None));

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn schema_v4_to_v5_migration_preserves_rows_and_falls_back_to_updated_at() {
        let dir = tmp();
        let db_path = dir.join(DB_FILE);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (
                     id TEXT PRIMARY KEY,
                     info TEXT NOT NULL,
                     cwd TEXT,
                     title TEXT,
                     name TEXT,
                     created_at INTEGER,
                     updated_at INTEGER,
                     extra TEXT,
                     parent TEXT,
                     stashed_resume TEXT,
                     pinned_at INTEGER
                 );
                 CREATE INDEX sessions_updated ON sessions(updated_at DESC);
                 CREATE INDEX sessions_cwd ON sessions(cwd, updated_at DESC);
                 CREATE INDEX sessions_parent ON sessions(parent, updated_at DESC);
                 CREATE INDEX sessions_name_nocase ON sessions(name COLLATE NOCASE);
                 CREATE INDEX sessions_pinned ON sessions(pinned_at DESC, updated_at DESC);
                 CREATE TABLE messages (
                     session_id TEXT NOT NULL,
                     seq INTEGER NOT NULL,
                     id TEXT NOT NULL,
                     time INTEGER,
                     data TEXT NOT NULL,
                     layout_meta TEXT,
                     PRIMARY KEY (session_id, seq)
                 );
                 CREATE VIRTUAL TABLE sessions_fts USING fts5(
                     id UNINDEXED, title, name, cwd, session_id, parent, tokenize='trigram'
                 );
                 CREATE TABLE session_groups (
                     id TEXT PRIMARY KEY, name TEXT NOT NULL, locked INTEGER NOT NULL DEFAULT 0,
                     created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE session_group_members (
                     group_id TEXT NOT NULL REFERENCES session_groups(id) ON DELETE CASCADE,
                     session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                     position INTEGER NOT NULL, PRIMARY KEY (group_id, session_id)
                 );
                 PRAGMA user_version = 4;",
            )
            .unwrap();
            for (id, updated) in [("ses_v4_a", 100i64), ("ses_v4_b", 300i64)] {
                let inf = info(id, "/work/v4", updated);
                conn.execute(
                    "INSERT INTO sessions (id, info, cwd, title, name, created_at, updated_at, extra, parent, pinned_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    params![
                        inf.id,
                        serde_json::to_string(&inf).unwrap(),
                        inf.cwd,
                        inf.title,
                        inf.name,
                        inf.created_at,
                        inf.updated_at,
                        "{}",
                        Option::<String>::None,
                        Option::<i64>::None,
                    ],
                )
                .unwrap();
            }
        }

        let store = Store::new(dir.clone());
        let mut p_c = persisted("ses_v5_c", "/work/v4", 200, vec![msg("m1", "c")]);
        p_c.info.closed_at = Some(500);
        store.save(p_c);
        store.flush().unwrap();

        let loaded_a = store.load("ses_v4_a").unwrap();
        assert_eq!(loaded_a.info.closed_at, None);
        let ids: Vec<String> = store.list().into_iter().map(|i| i.id).collect();
        assert_eq!(ids, ["ses_v5_c", "ses_v4_b", "ses_v4_a"]);
        store.close().unwrap();

        let conn = Connection::open(&db_path).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let closed_col: Option<i64> = conn
            .query_row(
                "SELECT closed_at FROM sessions WHERE id = 'ses_v5_c'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(closed_col, Some(500));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn page_for_excluding_reverse_matches_forward_across_boundaries() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        let specs = [
            ("ses_pin_hi", "/a", 10, Some(900), Some(100)),
            ("ses_pin_lo", "/a", 20, Some(800), None),
            ("ses_live", "/a", 999, None, None),
            ("ses_c500", "/a", 50, None, Some(500)),
            ("ses_u400", "/a", 400, None, None),
            ("ses_tie_b", "/a", 100, None, Some(300)),
            ("ses_tie_a", "/b", 300, None, None),
            ("ses_c200", "/a", 150, None, Some(200)),
            ("ses_u100", "/a", 100, None, None),
        ];
        for (id, cwd, updated, pinned, closed) in specs {
            let mut p = persisted(id, cwd, updated, vec![msg("m1", id)]);
            p.info.pinned_at = pinned;
            p.info.closed_at = closed;
            store.save(p);
        }
        store.flush().unwrap();

        let exclude = vec!["ses_live".to_string()];
        let full = store.list_for_excluding(None, None, Vec::new(), None, None, exclude.clone());
        let full_ids: Vec<String> = full.into_iter().map(|i| i.id).collect();
        assert_eq!(
            full_ids,
            [
                "ses_pin_hi",
                "ses_pin_lo",
                "ses_c500",
                "ses_u400",
                "ses_tie_b",
                "ses_tie_a",
                "ses_c200",
                "ses_u100",
            ]
        );
        let total = full_ids.len();
        for limit in [1usize, 2, 3, 5, 10] {
            for offset in 0..=(total + 2) {
                let (page, got_total) = store.page_for_excluding(
                    SessionQuery {
                        exclude_ids: exclude.clone(),
                        ..Default::default()
                    },
                    limit,
                    offset,
                );
                assert_eq!(got_total, total);
                let got_ids: Vec<String> = page.into_iter().map(|i| i.id).collect();
                let expected_slice: Vec<String> = if offset >= total {
                    Vec::new()
                } else {
                    full_ids[offset..(offset + limit).min(total)].to_vec()
                };
                assert_eq!(got_ids, expected_slice, "limit={limit} offset={offset}");
            }
        }

        // Filtered reverse paging also matches full filtered list.
        let filtered_full: Vec<String> = store
            .list_for_excluding(
                Some("/a".into()),
                None,
                Vec::new(),
                None,
                None,
                exclude.clone(),
            )
            .into_iter()
            .map(|i| i.id)
            .collect();
        let ft = filtered_full.len();
        for offset in 0..=(ft + 1) {
            let (page, got_total) = store.page_for_excluding(
                SessionQuery {
                    cwd: Some("/a".into()),
                    exclude_ids: exclude.clone(),
                    ..Default::default()
                },
                2,
                offset,
            );
            assert_eq!(got_total, ft);
            let got_ids: Vec<String> = page.into_iter().map(|i| i.id).collect();
            let expected: Vec<String> = if offset >= ft {
                Vec::new()
            } else {
                filtered_full[offset..(offset + 2).min(ft)].to_vec()
            };
            assert_eq!(got_ids, expected, "filtered offset={offset}");
        }

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn total_sessions_counter_tracks_insert_update_delete() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        let actual_count = || -> usize {
            let conn = Connection::open(&store.path).unwrap();
            conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0))
                .unwrap() as usize
        };

        assert_eq!(store.total_history_sessions(&[]), Some(0));
        // Empty save is skipped and must not increment counter.
        store.save(persisted("ses_empty", "/a", 1, Vec::new()));
        store.flush().unwrap();
        assert_eq!(store.total_history_sessions(&[]), Some(actual_count()));
        assert_eq!(store.total_history_sessions(&[]), Some(0));

        // Inserts increment; updates to existing rows do not.
        store.save(persisted("ses_1", "/a", 10, vec![msg("m1", "one")]));
        store.save(persisted("ses_2", "/a", 20, vec![msg("m1", "two")]));
        store.save(persisted(
            "ses_1",
            "/a",
            30,
            vec![msg("m1", "one"), msg("m2", "more")],
        ));
        store.flush().unwrap();
        assert_eq!(actual_count(), 2);
        assert_eq!(store.total_history_sessions(&[]), Some(2));
        assert_eq!(
            store.total_history_sessions(&["ses_1".into(), "ses_missing".into()]),
            Some(1)
        );

        // Evict cache via set_pinned, then save again -> still counts as update, not insert.
        store.set_pinned("ses_2", Some(500)).unwrap();
        let mut p2 = store.load("ses_2").unwrap();
        p2.info.title = "updated".into();
        store.save(p2);
        store.flush().unwrap();
        assert_eq!(actual_count(), 2);
        assert_eq!(store.total_history_sessions(&[]), Some(2));

        // Deletes decrement accurately; missing delete leaves counter untouched.
        store.delete("ses_1").unwrap();
        assert!(store.delete("ses_missing").is_err());
        assert_eq!(actual_count(), 1);
        assert_eq!(store.total_history_sessions(&[]), Some(1));
        store.delete("ses_2").unwrap();
        assert_eq!(actual_count(), 0);
        assert_eq!(store.total_history_sessions(&[]), Some(0));

        store.close().unwrap();
        assert_eq!(store.total_history_sessions(&[]), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
