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

use crate::attachments::{self, Depot};
use ref_proto::{Message, SessionInfo, compute_layout_meta};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
    /// Persisted revision observed on load (in-process optimistic concurrency token).
    #[serde(skip)]
    pub revision: Option<u64>,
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
    #[serde(default)]
    revision: u64,
}

/// Error of a database operation; it reaches callers as its message.
#[derive(Debug)]
struct StoreError {
    msg: String,
    conflict: bool,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError {
            msg: e.to_string(),
            conflict: false,
        }
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        StoreError {
            msg: e.to_string(),
            conflict: false,
        }
    }
}

impl From<String> for StoreError {
    fn from(msg: String) -> Self {
        StoreError {
            msg,
            conflict: false,
        }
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
    SaveLive(Box<Persisted>, Arc<TextBase>),
    SaveChecked(
        Box<Persisted>,
        Arc<TextBase>,
        Option<String>,
        Reply<SaveResult>,
    ),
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
    ReadStashedResume(String, Reply<Option<String>>),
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
        append: bool,
        reply: Reply<()>,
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
    Flush(Reply<()>),
    Close(Reply<()>),
}

#[derive(Debug, Clone)]
pub struct Store {
    pub path: PathBuf,
    tx: mpsc::Sender<Cmd>,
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
        std::thread::Builder::new()
            .name("ref-store".into())
            .spawn(move || db_thread(&data_dir, &p2, rx))
            .expect("spawning the store thread");
        Store { path, tx }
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

    pub(crate) fn save_live(&self, p: Persisted, base: Arc<TextBase>) -> bool {
        if !base.bind(&p.info.id) {
            tracing::warn!("session save rejected: session binding conflicted or invalid");
            return false;
        }
        if self.tx.send(Cmd::SaveLive(Box::new(p), base)).is_err() {
            tracing::warn!("session store is gone; save dropped");
            return false;
        }
        true
    }

    pub(crate) fn save_checked(
        &self,
        p: Persisted,
        base: Arc<TextBase>,
        stash: Option<String>,
    ) -> Result<SaveWait, String> {
        if !base.bind(&p.info.id) {
            return Err(CONFLICT_MSG.to_string());
        }
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Cmd::SaveChecked(Box::new(p), base, stash, reply))
            .map_err(|_| STORE_UNAVAILABLE.to_string())?;
        Ok(SaveWait { rx })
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
            return Err(CONFLICT_MSG.to_string());
        }
        self.call(|r| Cmd::LoadMessage(sid.into(), mid.into(), upper, r))
    }

    pub(crate) fn check_prefix(
        &self,
        sid: &str,
        window: u64,
        ids: Vec<String>,
    ) -> Result<(), String> {
        prefix_ids(sid, window, &ids).map_err(|_| CONFLICT_MSG.to_string())?;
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
            return Err(CONFLICT_MSG.to_string());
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

    pub(crate) fn read_stashed_resume(&self, id: &str) -> Result<Option<String>, String> {
        if !valid_id(id) {
            return Ok(None);
        }
        self.call(|r| Cmd::ReadStashedResume(id.to_string(), r))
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
        append: bool,
    ) -> Result<(), String> {
        self.call(|reply| Cmd::AddToGroup {
            group_id,
            session_id,
            position,
            append,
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
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) revision: u64,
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
    rx: mpsc::Receiver<Result<SaveResult, String>>,
}

impl SaveWait {
    pub(crate) fn wait(self, limit: Duration) -> Result<SaveResult, String> {
        match self.rx.recv_timeout(limit) {
            Ok(Ok(done)) => Ok(done),
            Ok(Err(e)) => Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!("timed out waiting for session save confirmation");
                Err("Timed out waiting for session save confirmation; please retry.".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                tracing::warn!("session store closed before confirming save");
                Err(STORE_UNAVAILABLE.to_string())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BaseState {
    Fresh,
    Committed(u64),
    Conflict,
}

pub(crate) struct TextBase {
    barrier: u64,
    repeated: HashSet<String>,
    state: Mutex<BaseState>,
    sid: std::sync::OnceLock<String>,
    failed: AtomicBool,
    notice: tokio::sync::watch::Sender<bool>,
}

impl TextBase {
    fn new(
        sid: Option<String>,
        barrier: u64,
        state: BaseState,
        repeated: HashSet<String>,
    ) -> Arc<Self> {
        let cell = std::sync::OnceLock::new();
        if let Some(s) = sid {
            let _ = cell.set(s);
        }
        Arc::new(Self {
            barrier,
            repeated,
            state: Mutex::new(state),
            sid: cell,
            failed: AtomicBool::new(false),
            notice: tokio::sync::watch::channel(false).0,
        })
    }

    // Never wait on the DB thread's state mutex from a session lock.
    fn bind(&self, sid: &str) -> bool {
        valid_id(sid) && !self.conflicted() && self.sid.get_or_init(|| sid.to_owned()) == sid
    }

    pub(crate) fn fresh() -> Arc<Self> {
        Self::new(None, 0, BaseState::Fresh, HashSet::new())
    }

    pub(crate) fn id_floor(&self) -> u64 {
        self.barrier
    }

    pub(crate) fn ambiguous(&self, mid: &str) -> bool {
        self.repeated.contains(mid)
    }

    pub(crate) fn floor(&self) -> u64 {
        0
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

const CONFLICT_MSG: &str = "Session history unavailable or changed; check before retrying.";

fn conflict() -> StoreError {
    StoreError {
        msg: CONFLICT_MSG.into(),
        conflict: true,
    }
}

fn ensure(ok: bool) -> DbResult<()> {
    ok.then_some(()).ok_or_else(conflict)
}

/// Last committed window for a live session, owned directly from the saved snapshot.
struct Cached {
    revision: u64,
    info: SessionInfo,
    reported: bool,
    context_notice: bool,
    model_explicit: bool,
    window_start_seq: u64,
    end: u64,
    messages: Vec<Message>,
}

impl Cached {
    fn from_persisted(p: Persisted, revision: u64) -> Self {
        let end = p.window_start_seq + p.messages.len() as u64;
        Self {
            revision,
            info: p.info,
            reported: p.reported,
            context_notice: p.context_notice,
            model_explicit: p.model_explicit,
            window_start_seq: p.window_start_seq,
            end,
            messages: p.messages,
        }
    }

    fn message_at(&self, seq: u64) -> Option<&Message> {
        let idx = seq.checked_sub(self.window_start_seq)?;
        self.messages.get(usize::try_from(idx).ok()?)
    }

    fn parent_unchanged(&self, p: &Persisted) -> bool {
        self.info == p.info
            && self.reported == p.reported
            && self.context_notice == p.context_notice
            && self.model_explicit == p.model_explicit
    }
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
    #[cfg(unix)]
    let existed = path.symlink_metadata().is_ok();
    let conn =
        Connection::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    #[cfg(unix)]
    if !existed {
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

fn db_thread(data_dir: &Path, path: &Path, rx: mpsc::Receiver<Cmd>) {
    let mut conn = match open(data_dir, path) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::error!("session store: {e}");
            None
        }
    };
    let mut depot: Option<Arc<Depot>> = None;
    if let Some(db) = conn.as_mut() {
        if import_json(db, data_dir).is_err() {
            tracing::warn!("importing legacy JSON sessions failed");
        }
        match attachments::open(data_dir, db) {
            Ok(d) => depot = Some(d),
            Err(e) => {
                tracing::warn!(
                    data_dir = %data_dir.display(),
                    db = %path.display(),
                    reason = ?e,
                    "attachment storage unavailable; continuing without attachment depot"
                );
            }
        }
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
        let mut batch = vec![first];
        while let Ok(c) = rx.try_recv() {
            batch.push(c);
        }
        let skip = superseded_saves(&batch);
        for (c, skip) in batch.into_iter().zip(skip) {
            let Some(db) = conn.as_mut() else {
                fail(c, &format!("{STORE_UNAVAILABLE} (see server log)"));
                continue;
            };
            match c {
                Cmd::Save(_) | Cmd::SaveLive(..) if skip => {}
                cmd @ (Cmd::Save(_) | Cmd::SaveLive(..) | Cmd::SaveChecked(..)) => {
                    let (p, base, stash, reply) = match cmd {
                        Cmd::Save(p) => (*p, None, None, None),
                        Cmd::SaveLive(p, base) => (*p, Some(base), None, None),
                        Cmd::SaveChecked(p, base, stash, r) => (*p, Some(base), stash, Some(r)),
                        _ => unreachable!(),
                    };
                    let sid = p.info.id.clone();
                    let result = commit_save(
                        db,
                        &mut cache,
                        &mut total_sessions,
                        p,
                        base.as_deref(),
                        stash.as_deref(),
                    );
                    if let Err(err) = &result {
                        if err.conflict
                            && let Some(b) = &base
                        {
                            b.mark_conflict();
                            if let Ok(mut state) = b.state.lock() {
                                *state = BaseState::Conflict;
                            }
                        }
                        cache.remove(&sid);
                        tracing::warn!(
                            session = %sid,
                            conflict = err.conflict,
                            error = %err,
                            "persisting session failed"
                        );
                    }
                    if let Some(r) = reply {
                        answer(r, result);
                    }
                }
                Cmd::Load(id, r) => answer(r, load_plain(db, &id)),
                Cmd::LoadForLive(id, r) => answer(r, load_for_live(db, &mut cache, &id)),
                Cmd::LoadMessage(sid, mid, upper, r) => {
                    answer(
                        r,
                        read_snapshot(db, |db| load_message(db, &sid, &mid, upper)),
                    );
                }
                Cmd::LoadMessagesRange(sid, start, end, r) => {
                    answer(r, load_messages_range(db, &sid, start, end));
                }
                Cmd::LoadMessagesRangeStrict(sid, start, end, r) => {
                    answer(
                        r,
                        read_snapshot(db, |db| load_messages_range_strict(db, &sid, start, end)),
                    );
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
                    cache.remove(&id);
                    answer(r, delete(db, &mut total_sessions, &id));
                }
                Cmd::SetPinned(id, pinned_at, r) => {
                    cache.remove(&id);
                    answer(r, set_pinned(db, &id, pinned_at));
                }
                Cmd::SetStashedResume(id, resume, r) => {
                    answer(r, set_stashed_resume(db, &id, resume.as_deref()));
                }
                Cmd::ReadStashedResume(id, r) => {
                    answer(r, read_stashed_resume(db, &id));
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
                    append,
                    reply,
                } => {
                    answer(
                        reply,
                        add_to_group(db, &group_id, &session_id, position, append),
                    );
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
                Cmd::Attachments(r) => {
                    let result = depot.clone().ok_or_else(|| {
                        StoreError::from(attachments::Failure::Unavailable.message())
                    });
                    answer(r, result);
                }
                Cmd::Flush(r) => {
                    answer(r, Ok(()));
                }
                Cmd::Close(r) => {
                    conn = None;
                    cache.clear();
                    depot = None;
                    answer(r, Ok(()));
                }
            }
        }
    }
    drop(conn);
    drop(cache);
    drop(depot);
}

/// Coalesce superseded unacknowledged saves within a contiguous run of save commands,
/// skipping across saves for other sessions (e.g. A1, B1, A2 coalesces A1) while never
/// crossing a read, flush, delete, changed base, or window shift.
fn superseded_saves(batch: &[Cmd]) -> Vec<bool> {
    let mut skip = vec![false; batch.len()];
    for (i, current) in batch.iter().enumerate() {
        let (p, cur_base) = match current {
            Cmd::Save(p) => (p, None),
            Cmd::SaveLive(p, base) => (p, Some(base)),
            _ => continue,
        };
        for later in &batch[i + 1..] {
            let (q, later_base) = match later {
                Cmd::Save(q) => (q, None),
                Cmd::SaveLive(q, b) | Cmd::SaveChecked(q, b, ..) => (q, Some(b)),
                _ => break,
            };
            if q.info.id != p.info.id {
                continue;
            }
            let compatible = match (cur_base, later_base) {
                (None, None) => p.revision == q.revision,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            };
            skip[i] = compatible
                && q.window_start_seq == p.window_start_seq
                && (!p.force_persist || q.force_persist)
                && (p.messages.is_empty() || !q.messages.is_empty());
            break;
        }
    }
    skip
}

/// Sends the result to the caller. A dropped receiver means the caller stopped waiting.
fn answer<T>(reply: Reply<T>, result: DbResult<T>) {
    let _ = reply.send(result.map_err(|e| e.msg));
}

fn fail(c: Cmd, msg: &str) {
    let m = StoreError::from(msg.to_string());
    match c {
        Cmd::Save(_) | Cmd::SaveLive(..) => {}
        Cmd::SaveChecked(_, _, _, r) => answer(r, Err(m)),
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
        Cmd::Flush(r) => answer(r, Err(m)),
        Cmd::SetPinned(_, _, r) => answer(r, Err(m)),
        Cmd::SetStashedResume(_, _, r) => answer(r, Err(m)),
        Cmd::ReadStashedResume(_, r) => answer(r, Err(m)),
        Cmd::AddToGroup { reply: r, .. } => answer(r, Err(m)),
        Cmd::ListGroups(r)
        | Cmd::CreateGroup { reply: r, .. }
        | Cmd::RenameGroup { reply: r, .. }
        | Cmd::SetGroupLocked { reply: r, .. }
        | Cmd::DeleteGroup { reply: r, .. }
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

fn parse_extra(sid: &str, raw: Option<&str>) -> Extra {
    match raw.map(serde_json::from_str::<Extra>) {
        None => Extra::default(),
        Some(Ok(e)) => e,
        Some(Err(e)) => {
            tracing::warn!(session = %sid, "corrupt extra, using defaults: {e}");
            Extra::default()
        }
    }
}

fn read_parent_revision(db: &Connection, sid: &str) -> DbResult<Option<u64>> {
    let row: Option<Option<String>> = db
        .prepare_cached("SELECT extra FROM sessions WHERE id = ?1")?
        .query_row([sid], |r| r.get(0))
        .optional()?;
    Ok(row.map(|extra| parse_extra(sid, extra.as_deref()).revision))
}

#[derive(Clone, Copy)]
enum ExpectedRev {
    Fresh,
    Exact(u64),
    Any,
}

#[cfg(test)]
fn save(
    db: &mut Connection,
    cache: &mut HashMap<String, Cached>,
    total_sessions: &mut usize,
    p: Persisted,
) -> DbResult<()> {
    commit_save(db, cache, total_sessions, p, None, None).map(|_| ())
}

fn commit_save(
    db: &mut Connection,
    cache: &mut HashMap<String, Cached>,
    total_sessions: &mut usize,
    p: Persisted,
    base: Option<&TextBase>,
    stash: Option<&str>,
) -> DbResult<SaveResult> {
    let sid = p.info.id.clone();
    ensure(valid_id(&sid) && base.is_none_or(|b| b.bind(&sid)))?;
    let expected = if let Some(b) = base {
        let state = *b.state.lock().map_err(|_| conflict())?;
        match state {
            BaseState::Fresh => ExpectedRev::Fresh,
            BaseState::Committed(rev) => ExpectedRev::Exact(rev),
            BaseState::Conflict => return Err(conflict()),
        }
    } else if let Some(rev) = p.revision {
        ExpectedRev::Exact(rev)
    } else {
        ExpectedRev::Any
    };

    let w = p.window_start_seq;
    let len = u64::try_from(p.messages.len()).map_err(|_| conflict())?;
    let new_end = w.checked_add(len).ok_or_else(conflict)?;
    ensure(i64::try_from(new_end).is_ok())?;
    if let Some(b) = base {
        ensure(b.id_floor() <= w)?;
    }

    // Fast path: unchanged snapshot against matching committed revision avoids a write transaction.
    if stash.is_none()
        && let ExpectedRev::Exact(exp_rev) = expected
        && let Some(cached) = cache.get(&sid)
        && cached.revision == exp_rev
        && cached.window_start_seq == w
        && cached.end == new_end
        && cached.parent_unchanged(&p)
        && cached.messages == p.messages
    {
        if read_parent_revision(db, &sid)? != Some(exp_rev) {
            return Err(conflict());
        }
        return Ok(SaveResult::Committed);
    }

    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let db_rev = read_parent_revision(&tx, &sid)?;
    let (fresh, cur_rev) = match (expected, db_rev) {
        (ExpectedRev::Fresh, None) => (true, 0),
        (ExpectedRev::Fresh, Some(_)) => return Err(conflict()),
        (ExpectedRev::Exact(exp), Some(actual)) if exp == actual => (false, actual),
        (ExpectedRev::Exact(_), _) => return Err(conflict()),
        (ExpectedRev::Any, None) => (true, 0),
        (ExpectedRev::Any, Some(actual)) => (false, actual),
    };

    if fresh {
        ensure(w == 0)?;
        if new_end == 0 && !p.force_persist && stash.is_none() {
            tx.commit()?;
            return Ok(SaveResult::SkippedEmpty);
        }
    }

    let cached = cache.get(&sid).filter(|c| !fresh && c.revision == cur_rev);
    let old_end = if fresh {
        0
    } else if let Some(c) = cached {
        c.end
    } else {
        physical_end(&tx, &sid)?
    };
    ensure(w <= old_end)?;

    if stash.is_none()
        && !fresh
        && let Some(c) = cached
        && c.window_start_seq == w
        && c.end == new_end
        && c.parent_unchanged(&p)
        && c.messages == p.messages
    {
        tx.commit()?;
        return Ok(SaveResult::Committed);
    }

    let next_rev = cur_rev.checked_add(1).ok_or_else(conflict)?;
    let extra = Extra {
        reported: p.reported,
        context_notice: p.context_notice,
        model_explicit: p.model_explicit,
        revision: next_rev,
    };
    let i = &p.info;
    let info_json = serde_json::to_string(i)?;
    let extra_json = serde_json::to_string(&extra)?;
    if fresh {
        if let Some(stashed_resume) = stash {
            tx.prepare_cached(
                "INSERT INTO sessions(id,info,cwd,title,name,created_at,updated_at,extra,parent,pinned_at,closed_at,stashed_resume)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            )?
            .execute(params![
                &i.id,
                &info_json,
                &i.cwd,
                &i.title,
                &i.name,
                i.created_at,
                i.updated_at,
                &extra_json,
                &i.parent,
                i.pinned_at,
                i.closed_at,
                stashed_resume
            ])?;
        } else {
            tx.prepare_cached(
                "INSERT INTO sessions(id,info,cwd,title,name,created_at,updated_at,extra,parent,pinned_at,closed_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            )?
            .execute(params![
                &i.id,
                &info_json,
                &i.cwd,
                &i.title,
                &i.name,
                i.created_at,
                i.updated_at,
                &extra_json,
                &i.parent,
                i.pinned_at,
                i.closed_at
            ])?;
        }
    } else {
        let fts_unchanged = cached.is_some_and(|c| {
            c.info.cwd == i.cwd
                && c.info.title == i.title
                && c.info.name == i.name
                && c.info.parent == i.parent
        });
        let updated = if fts_unchanged {
            if let Some(stashed_resume) = stash {
                tx.prepare_cached(
                    "UPDATE sessions
                     SET info=?2,created_at=?3,updated_at=?4,extra=?5,pinned_at=?6,closed_at=?7,stashed_resume=?8
                     WHERE id=?1",
                )?
                .execute(params![
                    &i.id,
                    &info_json,
                    i.created_at,
                    i.updated_at,
                    &extra_json,
                    i.pinned_at,
                    i.closed_at,
                    stashed_resume
                ])?
            } else {
                tx.prepare_cached(
                    "UPDATE sessions
                     SET info=?2,created_at=?3,updated_at=?4,extra=?5,pinned_at=?6,closed_at=?7
                     WHERE id=?1",
                )?
                .execute(params![
                    &i.id,
                    &info_json,
                    i.created_at,
                    i.updated_at,
                    &extra_json,
                    i.pinned_at,
                    i.closed_at
                ])?
            }
        } else if let Some(stashed_resume) = stash {
            tx.prepare_cached(
                "UPDATE sessions
                 SET info=?2,cwd=?3,title=?4,name=?5,created_at=?6,updated_at=?7,extra=?8,parent=?9,pinned_at=?10,closed_at=?11,stashed_resume=?12
                 WHERE id=?1",
            )?
            .execute(params![
                &i.id,
                &info_json,
                &i.cwd,
                &i.title,
                &i.name,
                i.created_at,
                i.updated_at,
                &extra_json,
                &i.parent,
                i.pinned_at,
                i.closed_at,
                stashed_resume
            ])?
        } else {
            tx.prepare_cached(
                "UPDATE sessions
                 SET info=?2,cwd=?3,title=?4,name=?5,created_at=?6,updated_at=?7,extra=?8,parent=?9,pinned_at=?10,closed_at=?11
                 WHERE id=?1",
            )?
            .execute(params![
                &i.id,
                &info_json,
                &i.cwd,
                &i.title,
                &i.name,
                i.created_at,
                i.updated_at,
                &extra_json,
                &i.parent,
                i.pinned_at,
                i.closed_at
            ])?
        };
        ensure(updated == 1)?;
    }

    let mut upsert = tx.prepare_cached(
        "INSERT INTO messages(session_id,seq,id,time,data,layout_meta)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(session_id,seq) DO UPDATE SET
             id=excluded.id,
             time=excluded.time,
             data=excluded.data,
             layout_meta=excluded.layout_meta",
    )?;
    for (idx, m) in p.messages.iter().enumerate() {
        let seq = w + idx as u64;
        if let Some(c) = cached
            && c.message_at(seq) == Some(m)
        {
            continue;
        }
        let data = serde_json::to_string(m)?;
        let meta = serde_json::to_string(&compute_layout_meta(seq, m))?;
        upsert.execute(params![&sid, seq as i64, &m.id, m.time, &data, &meta])?;
    }
    drop(upsert);

    if new_end < old_end {
        tx.prepare_cached("DELETE FROM messages WHERE session_id=?1 AND seq>=?2")?
            .execute(params![&sid, new_end as i64])?;
    }

    tx.commit()?;

    if let Some(b) = base {
        let mut state = b.state.lock().map_err(|_| conflict())?;
        if *state != BaseState::Conflict {
            *state = BaseState::Committed(next_rev);
        }
    }
    if fresh {
        *total_sessions += 1;
    }
    if p.info.closed_at.is_some() {
        cache.remove(&sid);
    } else {
        cache.insert(sid, Cached::from_persisted(p, next_rev));
    }
    Ok(SaveResult::Committed)
}

enum IdState {
    First,
    Invalid,
    Repeat { unreadable: bool },
}

fn load_messages_range_strict(
    db: &Connection,
    sid: &str,
    start: u64,
    end: u64,
) -> DbResult<StrictRange> {
    let revision = read_parent_revision(db, sid)?.ok_or_else(conflict)?;
    Ok(read_window(db, sid, start, end, revision, true)?.0)
}

fn read_window(
    db: &Connection,
    sid: &str,
    start: u64,
    end: u64,
    revision: u64,
    for_undo: bool,
) -> DbResult<(StrictRange, HashSet<String>)> {
    ensure(valid_id(sid) && start <= end && i64::try_from(end).is_ok())?;
    let mut first_summary = None;
    let mut writable_start = start;
    let mut messages = Vec::new();
    let mut repeated = HashSet::new();
    let mut ids = HashMap::<String, bool>::new();
    let mut next = start;

    {
        let mut stmt = db.prepare_cached(
            "SELECT seq,id,time,data FROM messages
             WHERE session_id=?1 AND seq>=?2 AND seq<?3 ORDER BY seq",
        )?;
        let mut rows = stmt.query(params![sid, start, end])?;
        while let Some(row) = rows.next()? {
            let seq: u64 = row.get(0)?;
            let id: String = row.get(1)?;
            ensure(seq == next)?;
            next = next.checked_add(1).ok_or_else(conflict)?;
            let time: Option<i64> = row.get(2)?;
            let data = row.get_ref(3)?.as_str().map_err(|_| conflict())?;
            let message = serde_json::from_str::<Message>(data).ok();
            if let Some(m) = &message {
                ensure(id == m.id && time.is_none_or(|t| t == m.time))?;
            }
            if seq == start {
                first_summary = message.as_ref().map(|m| {
                    m.role == ref_proto::Role::User
                        && matches!(m.source, ref_proto::MessageSource::Compaction)
                });
            }
            let state = if !valid_id(&id) {
                IdState::Invalid
            } else if let Some(unreadable) = ids.get_mut(&id) {
                *unreadable |= message.is_none();
                repeated.insert(id);
                IdState::Repeat {
                    unreadable: *unreadable,
                }
            } else {
                ids.insert(id, message.is_none());
                IdState::First
            };
            match (message, state) {
                (Some(m), IdState::First) => messages.push(m),
                (_, IdState::Repeat { unreadable: true }) if for_undo => return Err(conflict()),
                _ => {
                    writable_start = seq + 1;
                    messages.clear();
                }
            }
        }
    }
    ensure(next == end)?;

    if start > 0 && !messages.is_empty() {
        let window_ids = messages.iter().map(|m| m.id.as_str()).collect();
        let hits = batch_hits(db, sid, start, &window_ids)?;
        if let Some(last) = messages
            .iter()
            .rposition(|m| hits.get(&m.id) != Some(&Hits::Zero))
        {
            for m in &messages[..=last] {
                if hits.get(&m.id) != Some(&Hits::Zero) {
                    repeated.insert(m.id.clone());
                }
            }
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
    Ok((
        StrictRange {
            writable_start,
            messages,
            revision,
            first_summary,
            dup_anchor,
        },
        repeated,
    ))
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

fn physical_end(db: &Connection, sid: &str) -> DbResult<u64> {
    let (start, last): (Option<u64>, Option<u64>) = db.query_row(
        "SELECT min(seq),max(seq) FROM messages WHERE session_id=?1",
        [sid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure(start.is_none_or(|v| v == 0))?;
    Ok(last.map_or(0, |seq| seq + 1))
}

fn load_plain(db: &Connection, id: &str) -> DbResult<Persisted> {
    let tx = db.unchecked_transaction()?;
    let (info, extra) = read_parent(&tx, id)?;
    let mut stmt =
        tx.prepare_cached("SELECT data FROM messages WHERE session_id = ?1 ORDER BY seq")?;
    let mut rows = stmt.query([id])?;
    let mut messages = Vec::new();
    while let Some(row) = rows.next()? {
        if let Ok(m) = serde_json::from_str::<Message>(&row.get::<_, String>(0)?) {
            messages.push(m);
        }
    }
    drop(rows);
    drop(stmt);
    tx.commit()?;
    Ok(Persisted {
        info,
        messages,
        reported: extra.reported,
        context_notice: extra.context_notice,
        model_explicit: extra.model_explicit,
        window_start_seq: 0,
        force_persist: false,
        revision: Some(extra.revision),
    })
}

fn load_for_live(
    db: &Connection,
    cache: &mut HashMap<String, Cached>,
    id: &str,
) -> DbResult<LiveLoad> {
    cache.remove(id);
    let tx = db.unchecked_transaction()?;
    let (info, extra) = read_parent(&tx, id)?;
    ensure(info.id == id)?;
    let epoch = latest_compaction_seq(&tx, id)?;
    let end = physical_end(&tx, id)?;
    let (range, repeated) = read_window(&tx, id, epoch, end, extra.revision, false)?;
    ensure(epoch == 0 || range.first_summary != Some(false))?;
    tx.commit()?;
    let barrier = if range.dup_anchor.is_some() {
        range.writable_start
    } else {
        0
    };
    let base = TextBase::new(
        Some(id.to_string()),
        barrier,
        BaseState::Committed(extra.revision),
        repeated,
    );
    let p = Persisted {
        info,
        messages: range.messages,
        reported: extra.reported,
        context_notice: extra.context_notice,
        model_explicit: extra.model_explicit,
        window_start_seq: range.writable_start,
        force_persist: false,
        revision: Some(extra.revision),
    };
    cache.insert(
        id.to_string(),
        Cached::from_persisted(p.clone(), extra.revision),
    );
    Ok(LiveLoad {
        p,
        base,
        dup_anchor: range.dup_anchor,
    })
}

fn read_parent(db: &Connection, id: &str) -> DbResult<(SessionInfo, Extra)> {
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
    let info: SessionInfo =
        serde_json::from_str(&info).map_err(|e| format!("Session {id} is corrupt: {e}"))?;
    let extra = parse_extra(id, extra.as_deref());
    Ok((info, extra))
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

fn delete(db: &mut Connection, total_sessions: &mut usize, id: &str) -> DbResult<bool> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT info, extra FROM sessions WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((raw, extra_raw)) = row else {
        return Ok(None);
    };
    let mut info: SessionInfo =
        serde_json::from_str(&raw).map_err(|e| format!("Session {id} is corrupt: {e}"))?;
    let mut extra = parse_extra(id, extra_raw.as_deref());
    info.pinned_at = pinned_at;
    extra.revision = extra.revision.checked_add(1).ok_or_else(conflict)?;
    let updated = serde_json::to_string(&info)?;
    let extra_json = serde_json::to_string(&extra)?;
    tx.execute(
        "UPDATE sessions SET info = ?1, pinned_at = ?2, extra = ?3 WHERE id = ?4",
        params![updated, pinned_at, extra_json, id],
    )?;
    tx.commit()?;
    Ok(Some(info))
}

// ---------------------------------------------------------------------------
// Stash resume & group persistence
// ---------------------------------------------------------------------------

fn set_stashed_resume(db: &Connection, id: &str, resume: Option<&str>) -> DbResult<()> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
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

fn read_stashed_resume(db: &Connection, id: &str) -> DbResult<Option<String>> {
    let val: Option<String> = db
        .prepare_cached("SELECT stashed_resume FROM sessions WHERE id = ?1")?
        .query_row([id], |r| r.get(0))
        .optional()?
        .flatten();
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

fn next_group_position(tx: &Connection, group_id: &str) -> DbResult<i64> {
    let next: i64 = tx
        .prepare_cached(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM session_group_members WHERE group_id = ?1",
        )?
        .query_row([group_id], |r| r.get(0))?;
    Ok(next)
}

fn upsert_member_at(
    tx: &Connection,
    group_id: &str,
    session_id: &str,
    position: Option<u32>,
) -> DbResult<()> {
    let Some(target_pos) = position else {
        let existing: Option<i64> = tx
            .prepare_cached(
                "SELECT position FROM session_group_members WHERE group_id = ?1 AND session_id = ?2",
            )?
            .query_row(params![group_id, session_id], |r| r.get(0))
            .optional()?;
        if existing.is_some() {
            return Ok(());
        }
        let next_pos = next_group_position(tx, group_id)?;
        tx.prepare_cached(
            "INSERT INTO session_group_members (group_id, session_id, position) VALUES (?1, ?2, ?3)",
        )?
        .execute(params![group_id, session_id, next_pos])?;
        return Ok(());
    };
    let target_pos = target_pos as usize;
    let mut stmt = tx.prepare_cached(
        "SELECT session_id, position FROM session_group_members WHERE group_id = ?1 ORDER BY position ASC, session_id ASC",
    )?;
    let mut members: Vec<(String, i64)> = stmt
        .query_map([group_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let existing = members.iter().position(|(s, _)| s == session_id);
    let moved = existing.map(|idx| members.remove(idx));
    let idx = target_pos.min(members.len());
    if let Some((sid, old_pos)) = moved {
        members.insert(idx, (sid, old_pos));
    } else {
        tx.prepare_cached(
            "INSERT INTO session_group_members (group_id, session_id, position) VALUES (?1, ?2, ?3)",
        )?
        .execute(params![group_id, session_id, idx as i64])?;
        members.insert(idx, (session_id.to_string(), idx as i64));
    }

    let mut upd = tx.prepare_cached(
        "UPDATE session_group_members SET position = ?1 WHERE group_id = ?2 AND session_id = ?3",
    )?;
    for (new_pos, (sid, old_pos)) in members.iter().enumerate() {
        let pos = new_pos as i64;
        if *old_pos != pos {
            upd.execute(params![pos, group_id, sid])?;
        }
    }
    Ok(())
}

fn add_to_group(
    db: &mut Connection,
    group_id: &str,
    session_id: &str,
    position: Option<u32>,
    append: bool,
) -> DbResult<()> {
    let now = ref_proto::now_ms();
    let tx = db.transaction()?;
    ensure_group_exists(&tx, group_id)?;
    ensure_session_exists(&tx, session_id)?;
    if append {
        let pos = match position {
            Some(p) => i64::from(p),
            None => next_group_position(&tx, group_id)?,
        };
        tx.prepare_cached(
            "INSERT OR IGNORE INTO session_group_members (group_id, session_id, position) VALUES (?1, ?2, ?3)",
        )?
        .execute(params![group_id, session_id, pos])?;
    } else {
        upsert_member_at(&tx, group_id, session_id, position)?;
    }
    tx.prepare_cached("UPDATE session_groups SET updated_at = ?1 WHERE id = ?2")?
        .execute(params![now, group_id])?;
    tx.commit()?;
    Ok(())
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
            revision: 0,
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
            revision: None,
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
            save(&mut db, &mut HashMap::new(), &mut count, p).unwrap();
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
    fn incremental_save_writes_only_dirty_rows_and_skips_unchanged() {
        let dir = tmp();
        let path = dir.join(DB_FILE);
        let mut db = open(&dir, &path).unwrap();
        let mut cache = HashMap::new();
        let mut total = 0usize;
        let base = TextBase::fresh();

        let messages: Vec<Message> = (0..50)
            .map(|i| msg(&format!("m{i}"), &format!("body-{i}")))
            .collect();
        let mut p = persisted("ses_inc", "/", 10, messages);
        assert_eq!(
            commit_save(
                &mut db,
                &mut cache,
                &mut total,
                p.clone(),
                Some(&base),
                None,
            )
            .unwrap(),
            SaveResult::Committed
        );
        assert_eq!(total, 1);
        assert_eq!(read_parent_revision(&db, "ses_inc").unwrap(), Some(1));

        // Identical snapshot: zero SQL writes and revision stays at 1.
        let before_unchanged = db.total_changes();
        assert_eq!(
            commit_save(
                &mut db,
                &mut cache,
                &mut total,
                p.clone(),
                Some(&base),
                None,
            )
            .unwrap(),
            SaveResult::Committed
        );
        assert_eq!(db.total_changes(), before_unchanged);
        assert_eq!(read_parent_revision(&db, "ses_inc").unwrap(), Some(1));

        // Mutating 1 of 50 messages writes only the parent row + that 1 message row.
        p.messages[25] = msg("m25", "edited-25");
        let before_one = db.total_changes();
        assert_eq!(
            commit_save(
                &mut db,
                &mut cache,
                &mut total,
                p.clone(),
                Some(&base),
                None,
            )
            .unwrap(),
            SaveResult::Committed
        );
        assert_eq!(db.total_changes() - before_one, 2);
        assert_eq!(read_parent_revision(&db, "ses_inc").unwrap(), Some(2));

        // Truncating 5 messages from tail updates parent + deletes those 5 rows.
        p.messages.truncate(45);
        let before_trunc = db.total_changes();
        assert_eq!(
            commit_save(&mut db, &mut cache, &mut total, p, Some(&base), None).unwrap(),
            SaveResult::Committed
        );
        assert_eq!(db.total_changes() - before_trunc, 6);
        assert_eq!(read_parent_revision(&db, "ses_inc").unwrap(), Some(3));
        assert_eq!(rows(&path, "ses_inc").len(), 45);

        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn superseded_saves_coalesces_across_other_sessions() {
        let base_a = TextBase::fresh();
        let base_b = TextBase::fresh();
        let (tx, _rx) = mpsc::channel();
        let batch = [
            Cmd::SaveLive(
                Box::new(persisted("ses_a", "/", 1, vec![msg("a1", "1")])),
                base_a.clone(),
            ),
            Cmd::SaveLive(
                Box::new(persisted("ses_b", "/", 1, vec![msg("b1", "1")])),
                base_b.clone(),
            ),
            Cmd::SaveLive(
                Box::new(persisted(
                    "ses_a",
                    "/",
                    2,
                    vec![msg("a1", "1"), msg("a2", "2")],
                )),
                base_a.clone(),
            ),
            Cmd::SaveChecked(
                Box::new(persisted(
                    "ses_a",
                    "/",
                    3,
                    vec![msg("a1", "1"), msg("a2", "2"), msg("a3", "3")],
                )),
                base_a.clone(),
                None,
                tx,
            ),
        ];
        assert_eq!(superseded_saves(&batch), [true, false, true, false]);
    }

    #[test]
    fn stale_revision_is_rejected_and_marks_conflict() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        let base1 = TextBase::fresh();
        let p1 = persisted("ses_rev", "/", 1, vec![msg("m1", "initial")]);
        assert_eq!(
            store
                .save_checked(p1, base1.clone(), None)
                .unwrap()
                .wait(DB_BUSY_TIMEOUT)
                .unwrap(),
            SaveResult::Committed
        );

        // Second live load gets revision 1 and advances it to revision 2.
        let loaded = store.load_for_live("ses_rev").unwrap();
        let mut p2 = loaded.p;
        p2.messages.push(msg("m2", "winner"));
        assert_eq!(
            store
                .save_checked(p2, loaded.base.clone(), None)
                .unwrap()
                .wait(DB_BUSY_TIMEOUT)
                .unwrap(),
            SaveResult::Committed
        );

        // First live writer still holds revision 1 -> real conflict, does not overwrite winner.
        let stale = persisted(
            "ses_rev",
            "/",
            2,
            vec![msg("m1", "initial"), msg("m3", "stale")],
        );
        assert!(
            store
                .save_checked(stale, base1.clone(), None)
                .unwrap()
                .wait(DB_BUSY_TIMEOUT)
                .is_err()
        );
        assert!(base1.conflicted());
        let current = store.load("ses_rev").unwrap();
        assert_eq!(current.messages.len(), 2);
        assert_eq!(current.messages[1].raw_text(), "winner");

        // Explicit load -> save with stale Persisted.revision is also rejected.
        let mut old_plain = store.load("ses_rev").unwrap();
        old_plain.revision = Some(1);
        old_plain.messages[0] = msg("m1", "overwrite");
        store.save(old_plain);
        store.flush().unwrap();
        assert_eq!(
            store.load("ses_rev").unwrap().messages[0].raw_text(),
            "initial"
        );

        store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn busy_or_timeout_does_not_mark_conflict_and_allows_retry() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        let base = TextBase::fresh();
        let p = persisted("ses_retry", "/", 1, vec![msg("m1", "first")]);
        assert_eq!(
            store
                .save_checked(p.clone(), base.clone(), None)
                .unwrap()
                .wait(DB_BUSY_TIMEOUT)
                .unwrap(),
            SaveResult::Committed
        );

        // Timeout on SaveWait must NOT mark TextBase conflicted.
        let (_tx, rx) = mpsc::channel::<Result<SaveResult, String>>();
        let timed_out = SaveWait { rx }.wait(Duration::from_millis(1));
        assert!(timed_out.is_err());
        assert!(!base.conflicted());

        // Trigger a non-conflict SQLite write failure, then remove it and verify retry succeeds.
        let db = Connection::open(&store.path).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_once BEFORE INSERT ON messages
             WHEN NEW.id = 'm2'
             BEGIN SELECT RAISE(ABORT, 'simulated_io_error'); END;",
        )
        .unwrap();
        let mut p2 = p;
        p2.messages.push(msg("m2", "second"));
        assert!(
            store
                .save_checked(p2.clone(), base.clone(), None)
                .unwrap()
                .wait(DB_BUSY_TIMEOUT)
                .is_err()
        );
        assert!(!base.conflicted());

        db.execute_batch("DROP TRIGGER fail_once;").unwrap();
        drop(db);
        assert_eq!(
            store
                .save_checked(p2, base.clone(), None)
                .unwrap()
                .wait(DB_BUSY_TIMEOUT)
                .unwrap(),
            SaveResult::Committed
        );
        assert!(!base.conflicted());
        assert_eq!(store.load("ses_retry").unwrap().messages.len(), 2);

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
        use crate::attachments::{Key, tests::picture};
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
        drop(depot);
        store.close().unwrap();
        let marker = root.join(".store-id");
        let hidden = dir.join("hidden-id");
        std::fs::rename(&marker, &hidden).unwrap();
        let store = Store::new(dir.clone());
        assert!(store.attachments().is_err());
        assert!(!marker.exists());
        let p = store.load("s").unwrap();
        assert_eq!(p.messages[0].raw_text(), "preserved");
        assert!(matches!(&p.messages[0].parts[2], Part::Image {image, ..} if image == &picture()));
        store.close().unwrap();
        std::fs::rename(&hidden, &marker).unwrap();
        let saved = dir.join("unmounted");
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
            assert!(first.writable_start == 4999 && first.revision == read().revision);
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
    fn transactional_stash_and_non_destructive_read() {
        let dir = tmp();
        let store = Store::new(dir.clone());
        let base = TextBase::fresh();
        let p = persisted("ses_stash_tx", "/a", 10, vec![msg("m1", "hi")]);
        let payload = r#"{"kind":"continue","pending_queue":[]}"#.to_string();
        assert_eq!(
            store
                .save_checked(p.clone(), base.clone(), Some(payload.clone()))
                .unwrap()
                .wait(DB_BUSY_TIMEOUT)
                .unwrap(),
            SaveResult::Committed
        );
        // Non-destructive read returns the same payload repeatedly.
        assert_eq!(
            store
                .read_stashed_resume("ses_stash_tx")
                .unwrap()
                .as_deref(),
            Some(payload.as_str())
        );
        assert_eq!(
            store
                .read_stashed_resume("ses_stash_tx")
                .unwrap()
                .as_deref(),
            Some(payload.as_str())
        );
        // Ordinary save with stash=None must leave stashed_resume intact.
        let mut p2 = p;
        p2.messages.push(msg("m2", "follow-up"));
        assert_eq!(
            store
                .save_checked(p2, base.clone(), None)
                .unwrap()
                .wait(DB_BUSY_TIMEOUT)
                .unwrap(),
            SaveResult::Committed
        );
        assert_eq!(
            store
                .read_stashed_resume("ses_stash_tx")
                .unwrap()
                .as_deref(),
            Some(payload.as_str())
        );
        store.set_stashed_resume("ses_stash_tx", None).unwrap();
        assert!(store.read_stashed_resume("ses_stash_tx").unwrap().is_none());

        let _ = store.close();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn add_to_group_append_100_and_interactive_position() {
        let dir = tmp();
        let path = dir.join(DB_FILE);
        let mut conn = open(&dir, &path).unwrap();
        let mut cache = HashMap::new();
        let mut total_sessions = 0usize;
        for i in 0..100u32 {
            save(
                &mut conn,
                &mut cache,
                &mut total_sessions,
                persisted(
                    &format!("ses_{i:03}"),
                    "/a",
                    i as i64,
                    vec![msg(&format!("m{i}"), "x")],
                ),
            )
            .unwrap();
        }
        create_group(&mut conn, "grp_100", "Batch", &[]).unwrap();

        let before = conn.total_changes();
        for i in 0..100u32 {
            add_to_group(&mut conn, "grp_100", &format!("ses_{i:03}"), Some(i), true).unwrap();
        }
        let delta = conn.total_changes() - before;
        // 100 member INSERTs + 100 group updated_at UPDATEs; zero DELETE-all rebuilds.
        assert_eq!(delta, 200);

        let gs = list_groups_raw(&conn).unwrap();
        assert_eq!(gs.len(), 1);
        assert_eq!(gs[0].members.len(), 100);
        for (i, (sid, pos, _)) in gs[0].members.iter().enumerate() {
            assert_eq!(sid, &format!("ses_{i:03}"));
            assert_eq!(*pos, i as u32);
        }

        // Interactive add without position is a no-op for an existing member.
        let before_dup = conn.total_changes();
        add_to_group(&mut conn, "grp_100", "ses_000", None, false).unwrap();
        assert_eq!(conn.total_changes() - before_dup, 1); // only updated_at

        // Interactive move of ses_000 to position 2 shifts only the 3 affected rows (+ updated_at).
        let before_move = conn.total_changes();
        add_to_group(&mut conn, "grp_100", "ses_000", Some(2), false).unwrap();
        assert_eq!(conn.total_changes() - before_move, 4);

        let gs = list_groups_raw(&conn).unwrap();
        let head: Vec<&str> = gs[0]
            .members
            .iter()
            .take(4)
            .map(|(sid, _, _)| sid.as_str())
            .collect();
        assert_eq!(head, vec!["ses_001", "ses_002", "ses_000", "ses_003"]);

        drop(conn);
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
