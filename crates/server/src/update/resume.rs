//! Silent graceful session suspend/resume and post-update error handoff files.

use super::RestoreNotice;
use crate::util::lock;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ref_proto::{Message, MessageSource, SessionStatus, ToolState};
use serde::{Deserialize, Serialize};

use crate::attachments::{self, StateDir, StateFile};
use crate::hub::Hub;
use crate::session::{Session, SessionState, user_message};
use crate::store::Store;
use sha2::{Digest, Sha256};

use anyhow::{Context, ensure};
#[cfg(windows)]
use ref_win_install::{Decision, Id, Identity, Outcome, txn};
#[cfg(windows)]
use std::fs::File;
#[cfg(windows)]
use std::io::{self, Read, Write};
#[cfg(windows)]
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileDispositionInfo, FileRenameInfo, GetFileInformationByHandle,
    READ_CONTROL, SetFileInformationByHandle,
};

/// TTL for `update-resume.json` and `update-result.json` (10 minutes).
pub const RESUME_TTL_MS: i64 = 10 * 60 * 1000;
/// Allowed future clock skew when validating file timestamps (1 minute).
const MAX_FUTURE_SKEW_MS: i64 = 60 * 1000;

const RESUME_FILE: &str = "update-resume.json";
const RESULT_FILE: &str = "update-result.json";

const UPDATE_CONTINUE_REMINDER: &str = "[Reminder] This session was paused for a ref update restart and has been restored. Check the current state and continue your work from where you left off.";
const STOPPED_TOOLS_NOTE: &str = "Tool calls that were still running are marked cancelled and were not run again; they may have partly or fully run.";

/// Why a restored session was interrupted; picks the reminder it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartCause {
    Update,
    Stopped,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResumeKind {
    #[default]
    None,
    Continue,
    Reprompt {
        wait_kind: String,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingUpdateTool {
    pub session_id: String,
    pub message_id: String,
    pub call_id: String,
    pub part_index: usize,
    pub from_version: String,
    pub to_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuspendedSession {
    pub id: String,
    #[serde(default)]
    pub queue: Vec<Message>,
    #[serde(default)]
    pub kind: ResumeKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResume {
    pub created_at_ms: i64,
    pub updated_from: String,
    pub updated_to: String,
    #[serde(default)]
    pub sessions: Vec<SuspendedSession>,
    #[serde(default)]
    pub pending_update_tool: Option<PendingUpdateTool>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResultFile {
    pub created_at_ms: i64,
    pub from_version: String,
    pub to_version: String,
    pub error: String,
}

#[cfg(windows)]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManagedResume {
    pub install_id: Id,
    pub tx_id: Id,
    pub resume: UpdateResume,
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Restart {
    Started,
    Failed,
    NotAttempted,
}

#[cfg(windows)]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManagedResult {
    pub install_id: Id,
    pub tx_id: Id,
    pub from_version: String,
    pub to_version: String,
    pub created_at_ms: i64,
    pub decision: Option<Decision>,
    pub restart: Restart,
    pub receiver: Option<(u32, u64)>,
    pub error: Option<String>,
}

pub fn resume_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RESUME_FILE)
}

pub fn result_path(state_dir: &Path) -> PathBuf {
    state_dir.join(RESULT_FILE)
}

#[cfg(windows)]
pub(super) fn handoff_dir(
    state: &Path,
    install: ref_win_install::Id,
    tx: ref_win_install::Id,
) -> anyhow::Result<PathBuf> {
    ensure!(
        state.is_absolute()
            && !state
                .components()
                .any(|c| c == std::path::Component::ParentDir),
        "expected an absolute state directory"
    );
    Ok(state
        .join("updates")
        .join(install.to_string())
        .join(tx.to_string()))
}

// Reject reparse points component by component and deny directory renames
// for the duration of each operation. Missing ancestors are never created
// while reading. Only the final transaction directory must be brand new.
#[cfg(windows)]
fn pin_dir(dir: &Path, reserve: bool) -> anyhow::Result<Option<Vec<File>>> {
    let state = dir.ancestors().nth(3).context("missing state directory")?;
    let mut pins = Vec::new();
    for path in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if reserve && path.starts_with(state) && path != state {
            match std::fs::create_dir(path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path != dir => {}
                Err(e) => return Err(e.into()),
            }
        }
        let private = path.starts_with(state);
        let access = FILE_READ_ATTRIBUTES | if private { READ_CONTROL } else { 0 };
        let file = File::options()
            .read(true)
            .access_mode(access)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path);
        let file = match file {
            Err(e) if !reserve && e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        verify_object(&file, true)?;
        if private {
            super::managed::check_private(&file)?;
        }
        pins.push(file);
    }
    Ok(Some(pins))
}

#[cfg(windows)]
pub(super) fn reserve(dir: &Path) -> anyhow::Result<()> {
    pin_dir(dir, true)?.context("missing handoff directory")?;
    Ok(())
}

#[cfg(windows)]
fn verify_object(file: &File, dir: bool) -> anyhow::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && file.metadata()?.is_dir() == dir,
        "unsafe handoff object"
    );
    if !dir {
        ensure!(info.nNumberOfLinks == 1, "aliased handoff file");
        super::managed::check_private(file)?;
    }
    Ok(())
}

#[cfg(windows)]
fn rename_once(file: &File, target: &Path) -> anyhow::Result<()> {
    rename_once_marked(file, target, || {})
}

#[cfg(windows)]
fn rename_once_marked(file: &File, target: &Path, issue: impl FnOnce()) -> anyhow::Result<()> {
    use std::mem::{offset_of, size_of};
    use std::os::windows::ffi::OsStrExt;

    let name: Vec<u16> = std::path::absolute(target)?
        .as_os_str()
        .encode_wide()
        .collect();
    let bytes = name.len() * size_of::<u16>();
    let size = size_of::<FILE_RENAME_INFO>() + bytes;
    let mut buf = vec![0usize; size.div_ceil(size_of::<usize>())];
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: word-aligned and zeroed (ReplaceIfExists = FALSE). Allocate
    // the variable name tail in the same buffer and rename the open object.
    let renamed = unsafe {
        (*info).FileNameLength = bytes.try_into()?;
        let start = info
            .byte_add(offset_of!(FILE_RENAME_INFO, FileName))
            .cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), start, name.len());
        let size = size.try_into()?;
        issue();
        SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfo, info.cast(), size)
    };
    if renamed == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
fn delete_open(file: &File) -> anyhow::Result<()> {
    delete_open_marked(file, || {})
}

#[cfg(windows)]
fn delete_open_marked(file: &File, issue: impl FnOnce()) -> anyhow::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    issue();
    let removed = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    if removed == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn publish_once(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let dir = path.parent().context("missing update directory")?;
    let _pins = pin_dir(dir, false)?.context("missing update directory")?;
    let temp = dir.join(format!("{}.tmp", crate::util::random_hex(32)));
    let mut file = File::options()
        .create_new(true)
        .write(true)
        .access_mode(FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ)
        .open(temp)?;
    let publish = (|| -> anyhow::Result<()> {
        verify_object(&file, false)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        rename_once(&file, path)
    })();
    if let Err(e) = publish {
        delete_open(&file).with_context(|| format!("{e:#}; cannot remove unpublished handoff"))?;
        return Err(e);
    }
    Ok(())
}

#[cfg(windows)]
fn read_envelope<T: serde::de::DeserializeOwned + Serialize>(
    path: &Path,
    exclusive: bool,
) -> anyhow::Result<Option<(File, T)>> {
    let mut options = File::options();
    options
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    if exclusive {
        options
            .access_mode(FILE_GENERIC_READ | DELETE)
            .share_mode(0);
    } else {
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    let mut file = match options.open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    verify_object(&file, false)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let value: T =
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid update envelope"))?;
    // Reject unknown/defaulted nested fields without changing the portable codec.
    ensure!(
        serde_json::to_value(&value)? == serde_json::from_slice::<serde_json::Value>(&bytes)?,
        "incompatible update envelope"
    );
    Ok(Some((file, value)))
}

#[cfg(windows)]
pub(super) fn discard_ungranted(dir: &Path, tx: Id) -> anyhow::Result<()> {
    let _pins = pin_dir(dir, false)?.context("missing handoff directory")?;
    let (file, data) =
        read_envelope::<ManagedResume>(&resume_path(dir), true)?.context("missing resume")?;
    ensure!(data.tx_id == tx, "wrong resume to discard");
    delete_open(&file)
}

#[cfg(windows)]
fn managed_success(outcome: &ref_win_install::Outcome, running: &str, target: &str) -> bool {
    outcome.decision == ref_win_install::Decision::Committed
        && outcome.to_version == target
        && should_mark_just_updated(false, running, target)
}

#[cfg(windows)]
fn attempt(hub: &Hub, state: &Path) -> anyhow::Result<Option<(PathBuf, Option<Outcome>)>> {
    let Some(owner) = hub.update.checked_scope().map_err(anyhow::Error::msg)? else {
        return Ok(Some((state.to_owned(), None)));
    };
    let Some(last) = ref_win_install::txn::last(&owner)? else {
        return Ok(None);
    };
    let dir = handoff_dir(state, owner.install_id, last.tx_id)?;
    Ok(Some((dir, Some(last))))
}

const CLAIMED_FILE: &str = "update-resume.claimed";
#[cfg(windows)]
const FEEDBACK_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(windows)]
fn verify_resume(data: &ManagedResume, owner: &Identity, last: &Outcome) -> anyhow::Result<()> {
    ensure!(
        data.install_id == owner.install_id && data.tx_id == last.tx_id,
        "wrong resume transaction"
    );
    let resume = &data.resume;
    ensure!(
        is_fresh(resume.created_at_ms, ref_proto::now_ms()),
        "expired update resume"
    );
    ensure!(
        resume.updated_from == last.from_version && resume.updated_to == last.to_version,
        "wrong resume versions"
    );
    let mut ids = HashSet::new();
    ensure!(
        resume.sessions.iter().all(|s| ids.insert(s.id.as_str())),
        "duplicate suspended session"
    );
    if let Some(tool) = &resume.pending_update_tool {
        ensure!(
            tool.from_version == last.from_version
                && tool.to_version == last.to_version
                && ids.contains(tool.session_id.as_str()),
            "wrong pending update tool"
        );
    }
    Ok(())
}

#[cfg(windows)]
fn verify_result(result: &ManagedResult, owner: &Identity, last: &Outcome) -> anyhow::Result<bool> {
    ensure!(
        result.install_id == owner.install_id
            && result.tx_id == last.tx_id
            && result.from_version == last.from_version
            && result.to_version == last.to_version,
        "wrong restart transaction or versions"
    );
    ensure!(
        is_fresh(result.created_at_ms, ref_proto::now_ms()),
        "expired restart feedback"
    );
    ensure!(
        result.decision == Some(last.decision),
        "unconfirmed installation decision; inspect .ref-setup"
    );
    ensure!(
        last.decision != Decision::Cancelled,
        "update cancelled; inspect suspended sessions manually"
    );
    match result.restart {
        Restart::Started => {
            ensure!(result.receiver.is_some(), "missing restart receiver");
            ensure!(
                result.error.is_none() == (last.decision == Decision::Committed),
                "conflicting restart feedback"
            );
        }
        Restart::Failed => ensure!(result.error.is_some(), "missing restart error"),
        Restart::NotAttempted => {
            anyhow::bail!("restart not attempted; inspect suspended sessions manually")
        }
    }
    super::managed::is_receiver(&owner.app, result.receiver)
}

/// A second server sharing this private state root must not replace `last`
/// while the restart receiver is still entitled to claim its queues.
#[cfg(windows)]
pub(super) fn ensure_no_pending(state: &Path, owner: &Identity) -> anyhow::Result<()> {
    let Some(last) = txn::last(owner)? else {
        return Ok(());
    };
    if last.decision == Decision::Cancelled {
        return Ok(());
    }
    let dir = handoff_dir(state, owner.install_id, last.tx_id)?;
    let Some(_pins) = pin_dir(&dir, false)? else {
        return Ok(());
    };
    let Some((file, data)) = read_envelope::<ManagedResume>(&resume_path(&dir), false)? else {
        return Ok(());
    };
    drop(file);
    let now = ref_proto::now_ms();
    if now.saturating_sub(data.resume.created_at_ms) > RESUME_TTL_MS {
        return Ok(());
    }
    verify_resume(&data, owner, &last)?;
    if let Some((_, result)) = read_envelope::<ManagedResult>(&result_path(&dir), false)?
        && result.install_id == owner.install_id
        && result.tx_id == last.tx_id
        && result.from_version == last.from_version
        && result.to_version == last.to_version
        && result.restart == Restart::NotAttempted
    {
        return Ok(());
    }
    anyhow::bail!("Waiting for the previous update receiver to claim suspended sessions")
}

#[cfg(windows)]
async fn read_exclusive<T: serde::de::DeserializeOwned + Serialize>(
    path: &Path,
) -> anyhow::Result<Option<(File, T)>> {
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

    // A status probe may have opened the file just before this claim.
    const PROBE_GRACE: std::time::Duration = std::time::Duration::from_millis(500);
    let until = tokio::time::Instant::now() + PROBE_GRACE;
    loop {
        match read_envelope(path, true) {
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .and_then(io::Error::raw_os_error)
                    == Some(ERROR_SHARING_VIOLATION as i32)
                    && tokio::time::Instant::now() < until =>
            {
                tokio::time::sleep(super::apply::PROCESS_POLL_INTERVAL).await;
            }
            other => return other,
        }
    }
}

#[cfg(windows)]
async fn claim_managed(
    dir: &Path,
    owner: &Identity,
    last: &Outcome,
    store: Option<&Store>,
    flight: &RestoreOwner,
) -> anyhow::Result<Option<(Claimed, Arc<ManagedResult>)>> {
    let Some(_pins) = pin_dir(dir, false)? else {
        return Ok(None);
    };
    let resume = resume_path(dir);
    let Some((file, data)) = read_envelope::<ManagedResume>(&resume, false)? else {
        return Ok(None);
    };
    verify_resume(&data, owner, last)?;
    drop((file, data));
    let result = result_path(dir);
    let until = tokio::time::Instant::now() + FEEDBACK_WAIT;
    loop {
        if let Some((_, feedback)) = read_envelope::<ManagedResult>(&result, false)? {
            if !verify_result(&feedback, owner, last)? {
                return Ok(None);
            }
            break;
        }
        match std::fs::symlink_metadata(&resume) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => ensure!(other?.is_file(), "resume replaced during handoff"),
        }
        ensure!(
            tokio::time::Instant::now() < until,
            "restart feedback unconfirmed; inspect the update handoff"
        );
        tokio::time::sleep(super::apply::PROCESS_POLL_INTERVAL).await;
    }
    #[cfg(test)]
    flight.hub.update.claim_step.hit(Step::Observed)?;
    // Only this open object can be renamed. A competing reader may win or
    // force both to stop, but can never execute a second copy.
    let Some((file, data)) = read_exclusive::<ManagedResume>(&resume).await? else {
        return Ok(None);
    };
    let (report, feedback) = read_exclusive::<ManagedResult>(&result)
        .await?
        .context("restart feedback lost")?;
    verify_resume(&data, owner, last)?;
    if !verify_result(&feedback, owner, last)? {
        return Ok(None);
    }
    let latest = txn::last(owner)?.context("lost maintenance decision")?;
    ensure!(
        latest.tx_id == last.tx_id
            && latest.decision == last.decision
            && latest.from_version == last.from_version
            && latest.to_version == last.to_version,
        "update decision changed"
    );
    let expected = if last.decision == Decision::Committed {
        &last.to_version
    } else {
        &last.from_version
    };
    ensure!(
        txn::current_version(owner)? == *expected,
        "installed generation changed"
    );
    let scope = Scope::open(dir, Some(format!("{}/{}", owner.install_id, last.tx_id)))?;
    validate(&data.resume, &scope, store)?;
    let feedback = Arc::new(feedback);
    flight.remember(Incoming::Managed {
        resume: Arc::new(data.resume.clone()),
        feedback: feedback.clone(),
    })?;
    #[cfg(test)]
    flight.hub.update.claim_step.hit(Step::BeforeRename)?;
    rename_once_marked(&file, &dir.join(CLAIMED_FILE), || flight.mark_issued())
        .context("cannot claim suspended sessions")?;
    #[cfg(test)]
    flight.hub.update.claim_step.hit(Step::Renamed)?;
    delete_open_marked(&report, || flight.mark_issued())
        .context("cannot clear claimed feedback; inspect manually")?;
    #[cfg(test)]
    flight.hub.update.claim_step.hit(Step::FeedbackRemoved)?;
    delete_open_marked(&file, || flight.mark_issued())
        .context("cannot clear claimed sessions; inspect manually")?;
    drop((file, report));
    for path in [resume, result, dir.join(CLAIMED_FILE)] {
        ensure!(
            matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound),
            SLOT_ERROR
        );
    }
    #[cfg(test)]
    flight.hub.update.claim_step.hit(Step::Removed)?;
    Ok(Some((
        Claimed {
            resume: data.resume,
            scope,
            #[cfg(test)]
            step: flight.hub.update.claim_step.clone(),
        },
        feedback,
    )))
}

#[cfg(windows)]
fn restart_succeeded(last: &Outcome, result: &ManagedResult, running: &str, target: &str) -> bool {
    managed_success(last, running, target)
        && result.restart == Restart::Started
        && result
            .receiver
            .is_some_and(|(pid, _)| pid == std::process::id())
        && result.error.is_none()
}

pub(crate) fn infer_resume_kind(st: &SessionState) -> ResumeKind {
    match &st.info.status {
        SessionStatus::Idle => ResumeKind::None,
        SessionStatus::Busy
        | SessionStatus::Running
        | SessionStatus::Retrying { .. }
        | SessionStatus::Compacting => ResumeKind::Continue,
        SessionStatus::WaitingPermission => {
            let tools: Vec<&str> = st.perms.iter().map(|p| p.request.tool.as_str()).collect();
            let detail = if tools.is_empty() {
                "permission".to_string()
            } else {
                tools.join(", ")
            };
            ResumeKind::Reprompt {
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
            ResumeKind::Reprompt {
                wait_kind: "question".into(),
                detail,
            }
        }
    }
}

struct Held {
    session: Arc<Session>,
    run: Option<u64>,
    queue: Arc<[Message]>,
}

pub(super) struct Suspension {
    hub: Arc<Hub>,
    _edit: tokio::sync::OwnedRwLockWriteGuard<()>,
    held: Vec<Held>,
    resume: Option<UpdateResume>,
    slot: Option<PortableSlot>,
    settled: bool,
}

fn current(hub: &Hub, session: &Arc<Session>, st: &SessionState) -> bool {
    !st.closed
        && hub
            .session(&session.id)
            .is_some_and(|live| Arc::ptr_eq(&live, session))
}

impl Held {
    fn owns(&self, hub: &Hub, st: &SessionState) -> bool {
        current(hub, &self.session, st)
            && st
                .handoff_queue
                .as_ref()
                .is_some_and(|shadow| Arc::ptr_eq(shadow, &self.queue))
    }

    fn restore(&self, hub: &Arc<Hub>) -> anyhow::Result<()> {
        let s = &self.session;
        let mut st = s.lock();
        ensure!(self.owns(hub, &st), SLOT_ERROR);
        let mut restore = Vec::new();
        for msg in self.queue.iter() {
            let mut matches = st
                .messages
                .iter()
                .chain(&st.queue)
                .filter(|m| m.id == msg.id);
            if let Some(existing) = matches.next() {
                ensure!(
                    matches.next().is_none() && crate::session::same_handoff_message(existing, msg),
                    SLOT_ERROR
                );
            }
            if !st.messages.iter().any(|m| m.id == msg.id) {
                restore.push(msg.clone());
            }
        }
        let held_ids: HashSet<_> = self.queue.iter().map(|m| &m.id).collect();
        st.queue.retain(|m| !held_ids.contains(&m.id));
        for msg in restore.into_iter().rev() {
            st.queue.push_front(msg);
        }
        st.handoff_queue = None;
        let finished = self.run.filter(|id| {
            st.run.is_none()
                && st.last_run_id == Some(*id)
                && !st.queue.is_empty()
                && !hub.shutdown.is_cancelled()
                && !st.text_base.conflicted()
        });
        let human = st
            .queue
            .iter()
            .any(|m| matches!(m.source, MessageSource::Human | MessageSource::Spawn { .. }));
        if finished.is_some() && st.user_aborted && !human {
            while let Some(m) = st.queue.pop_front() {
                hub.emit_message(&s.id, &m);
                st.push_message(m);
            }
        }
        crate::engine::emit_queue(hub, s, &st);
        drop(st);
        crate::ops::persist(hub, s);
        if let Some(run) = finished {
            crate::engine::resume_restored_run(hub, s, run);
        }
        Ok(())
    }
}

impl Suspension {
    fn departing(&self) {
        self.hub
            .update
            .departing
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn rollback(mut self) -> anyhow::Result<()> {
        let mut failed = false;
        for held in &self.held {
            if held.restore(&self.hub).is_err() {
                tracing::error!("update queue ownership changed; retained handoff shadow");
                failed = true;
            }
        }
        if !failed
            && self
                .slot
                .as_mut()
                .is_some_and(|slot| slot.discard().is_err())
        {
            tracing::error!("update handoff cleanup unconfirmed; inspect update state");
            failed = true;
        }
        self.settled = true;
        ensure!(!failed, SLOT_ERROR);
        Ok(())
    }

    pub(super) fn commit(mut self) -> UpdateResume {
        self.departing();
        self.settled = true;
        if self.slot.as_mut().is_some_and(|slot| slot.grant().is_err()) {
            tracing::error!(
                "updater launched but resume grant uncertain; retaining handoff protection"
            );
            self.hub.update.set_post_update_error(SLOT_ERROR.into());
        } else {
            for held in &self.held {
                let mut st = held.session.lock();
                if held.owns(&self.hub, &st) {
                    st.handoff_queue = None;
                } else {
                    tracing::error!("session changed after update grant; retaining handoff shadow");
                }
            }
        }
        self.resume.take().expect("unsettled handoff")
    }

    #[cfg(windows)]
    pub(super) fn uncertain(mut self) {
        self.departing();
        self.settled = true;
    }
}

impl Drop for Suspension {
    fn drop(&mut self) {
        if !self.settled {
            self.departing();
            tracing::error!("update handoff unresolved; retained queues and protection");
        }
    }
}

pub(super) fn suspend_for_apply(
    hub: &Arc<Hub>,
    state_dir: &Path,
    from_version: &str,
    to_version: &str,
    pending_tool: Option<PendingUpdateTool>,
) -> anyhow::Result<Suspension> {
    let edit = hub.update.begin_handoff().map_err(anyhow::Error::msg)?;
    ensure!(!hub.shutdown.is_cancelled(), SLOT_ERROR);
    let held = PortableSlot::open(state_dir, true)?.context(SLOT_ERROR)?;
    ensure!(!hub.shutdown.is_cancelled(), SLOT_ERROR);
    #[cfg(test)]
    let held = PortableSlot {
        step: hub.update.claim_step.clone(),
        ..held
    };
    let scope = held.scope();
    ensure!(scope.valid(), SLOT_ERROR);
    slot(held.lock.verify())?;
    let suspension = Suspension {
        hub: hub.clone(),
        _edit: edit,
        held: Vec::new(),
        resume: None,
        slot: Some(held),
        settled: false,
    };
    capture_with(
        suspension,
        &scope,
        from_version,
        to_version,
        pending_tool,
        |s, resume| {
            validate(resume, &scope, Some(&s.hub.store))?;
            s.slot.as_mut().context(SLOT_ERROR)?.publish(resume)
        },
    )
}

fn pending_matches(st: &SessionState, tool: &PendingUpdateTool, restoring: bool) -> bool {
    let Some(index) = st.find_message(&tool.message_id) else {
        return false;
    };
    if !st.writable_from().is_some_and(|start| index >= start) {
        return false;
    }
    let message = &st.messages[index];
    message.role == ref_proto::Role::Assistant
        && matches!(message.parts.get(tool.part_index),
        Some(ref_proto::Part::Tool { call_id, name, state, .. }) if call_id == &tool.call_id
            && name == "ref_update" && (*state == ToolState::Running || (restoring && *state == ToolState::Cancelled)))
}

#[cfg(any(windows, test))]
pub(super) fn suspend_with(
    hub: &Arc<Hub>,
    scope: &Scope,
    from_version: &str,
    to_version: &str,
    pending_tool: Option<PendingUpdateTool>,
    publish: impl FnOnce(&UpdateResume) -> anyhow::Result<()>,
) -> anyhow::Result<Suspension> {
    let edit = hub.update.begin_handoff().map_err(anyhow::Error::msg)?;
    ensure!(!hub.shutdown.is_cancelled(), SLOT_ERROR);
    let suspension = Suspension {
        hub: hub.clone(),
        _edit: edit,
        held: Vec::new(),
        resume: None,
        slot: None,
        settled: false,
    };
    capture_with(
        suspension,
        scope,
        from_version,
        to_version,
        pending_tool,
        |_, resume| publish(resume),
    )
}

fn capture_with(
    mut suspension: Suspension,
    scope: &Scope,
    from_version: &str,
    to_version: &str,
    pending_tool: Option<PendingUpdateTool>,
    publish: impl FnOnce(&mut Suspension, &UpdateResume) -> anyhow::Result<()>,
) -> anyhow::Result<Suspension> {
    let hub = &suspension.hub.clone();
    let capture = (|| -> anyhow::Result<UpdateResume> {
        let mut sessions = Vec::new();
        let mut captured_tool = None;
        let text_only = !hub.store.reference_lease().map_err(anyhow::Error::msg)?;
        for s in hub.sessions() {
            let mut st = s.lock();
            if st.closed {
                continue;
            }
            ensure!(
                current(hub, &s, &st) && st.handoff_queue.is_none() && !st.text_base.conflicted(),
                SLOT_ERROR
            );
            let kind = if let Some(tool) = pending_tool.as_ref().filter(|pt| pt.session_id == s.id)
            {
                ensure!(
                    pending_matches(&st, tool, false)
                        && tool.from_version == from_version
                        && tool.to_version == to_version,
                    SLOT_ERROR
                );
                captured_tool = Some(tool.clone());
                ResumeKind::None
            } else {
                infer_resume_kind(&st)
            };
            let mut ids = HashSet::new();
            ensure!(st.queue.iter().all(|m| ids.insert(&m.id)), SLOT_ERROR);
            ensure!(st.messages.iter().all(|m| !ids.contains(&m.id)), SLOT_ERROR);
            drop(ids);
            let queue: Arc<[Message]> = st.queue.drain(..).collect::<Vec<_>>().into();
            st.handoff_queue = Some(queue.clone());
            st.force_persist = true;
            suspension.held.push(Held {
                session: s.clone(),
                run: st.run.as_ref().map(|run| run.id),
                queue: queue.clone(),
            });
            let base = st.text_base.clone();
            if text_only {
                ensure!(crate::ops::persist_locked(hub, &s, &st, true), SLOT_ERROR);
            }
            drop(st);
            if text_only {
                hub.store
                    .check_text_save(base)
                    .map_err(anyhow::Error::msg)?;
            }
            sessions.push(SuspendedSession {
                id: s.id.clone(),
                queue: queue.to_vec(),
                kind,
            });
        }
        let resume = UpdateResume {
            created_at_ms: ref_proto::now_ms(),
            updated_from: from_version.to_owned(),
            updated_to: to_version.to_owned(),
            sessions,
            pending_update_tool: captured_tool,
        };
        attachments::pin_handoff(&hub.store, &resume, scope).map_err(anyhow::Error::msg)?;
        for held in &suspension.held {
            let st = held.session.lock();
            ensure!(
                held.owns(hub, &st) && !st.text_base.conflicted(),
                SLOT_ERROR
            );
        }
        ensure!(!hub.shutdown.is_cancelled(), SLOT_ERROR);
        publish(&mut suspension, &resume)?;
        Ok(resume)
    })();
    match capture {
        Ok(resume) => {
            suspension.resume = Some(resume);
            Ok(suspension)
        }
        Err(_) => {
            super::fail_pending_update_tool(hub, "Session handoff failed.");
            suspension.rollback()?;
            anyhow::bail!(SLOT_ERROR)
        }
    }
}

const PENDING_FILE: &str = "update-resume.pending";
pub(super) const SLOT_ERROR: &str =
    "Cannot verify the update handoff. Inspect update state before retrying.";
const MAX_RESUME: u64 = 128 << 20;

#[derive(Clone, Serialize)]
pub(crate) struct Scope {
    directory: (u64, u64),
    attempt: Option<String>,
}

impl Scope {
    #[cfg(any(windows, test))]
    pub(super) fn open(dir: &Path, attempt: Option<String>) -> anyhow::Result<Self> {
        let directory = slot(attachments::state_dir(dir))?.id();
        let scope = Self { directory, attempt };
        ensure!(scope.valid(), SLOT_ERROR);
        Ok(scope)
    }

    fn valid(&self) -> bool {
        self.directory.1 != 0
            && self.attempt.as_deref().is_none_or(|attempt| {
                attempt.len() == 65
                    && attempt.as_bytes()[32] == b'/'
                    && attempt
                        .bytes()
                        .enumerate()
                        .all(|(i, c)| i == 32 || matches!(c, b'0'..=b'9' | b'a'..=b'f'))
            })
    }
}

pub(crate) struct Claimed {
    resume: UpdateResume,
    scope: Scope,
    #[cfg(test)]
    step: Arc<Breakpoint>,
}

impl Claimed {
    #[cfg(test)]
    pub(crate) fn at_retirement(&self) {
        self.step.hit(Step::Immediate).unwrap();
    }

    pub(crate) fn parts(&self) -> (&UpdateResume, &Scope) {
        (&self.resume, &self.scope)
    }
}

fn validate(resume: &UpdateResume, scope: &Scope, store: Option<&Store>) -> anyhow::Result<()> {
    ensure!(
        scope.valid()
            && !resume.updated_from.trim().is_empty()
            && !resume.updated_to.trim().is_empty(),
        SLOT_ERROR
    );
    let mut sessions = HashSet::new();
    let mut messages = HashSet::new();
    for s in &resume.sessions {
        ensure!(
            crate::store::valid_id(&s.id) && sessions.insert(&s.id),
            SLOT_ERROR
        );
        for m in &s.queue {
            ensure!(
                crate::store::valid_id(&m.id) && messages.insert(&m.id),
                SLOT_ERROR
            );
            ensure!(
                m.role == ref_proto::Role::User
                    && matches!(
                        m.source,
                        MessageSource::Human
                            | MessageSource::Peer { .. }
                            | MessageSource::Spawn { .. }
                            | MessageSource::Shell
                            | MessageSource::Reminder
                    ),
                SLOT_ERROR
            );
            ensure!(
                m.parts.iter().all(|part| match part {
                    ref_proto::Part::Text { .. } => true,
                    ref_proto::Part::Image { image, .. } =>
                        matches!(m.source, MessageSource::Human)
                            && (image.is_stub() || (image.id.is_none() && image.size.is_none())),
                    _ => false,
                }),
                SLOT_ERROR
            );
            ensure!(
                m.goal_context.as_ref().is_none_or(|goal| goal
                    .images
                    .iter()
                    .all(|img| !img.is_stub() && img.id.is_none() && img.size.is_none())),
                SLOT_ERROR
            );
            ensure!(store.is_some() || attachments::valid_import(m), SLOT_ERROR);
        }
    }
    validate_pending(resume)?;
    if let Some(store) = store {
        attachments::verify_handoff(store, resume, scope)
            .map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
    }
    Ok(())
}

fn validate_pending(resume: &UpdateResume) -> anyhow::Result<()> {
    if let Some(tool) = &resume.pending_update_tool {
        let mut callers = resume.sessions.iter().filter(|s| s.id == tool.session_id);
        ensure!(
            callers.next().is_some_and(|s| s.kind == ResumeKind::None)
                && callers.next().is_none()
                && crate::store::valid_id(&tool.message_id)
                && !tool.call_id.trim().is_empty()
                && tool.from_version == resume.updated_from
                && tool.to_version == resume.updated_to
                && !resume
                    .sessions
                    .iter()
                    .flat_map(|s| &s.queue)
                    .any(|m| m.id == tool.message_id),
            SLOT_ERROR
        );
    }
    Ok(())
}

fn slot<T>(result: Result<T, attachments::Failure>) -> anyhow::Result<T> {
    result.map_err(|_| anyhow::anyhow!(SLOT_ERROR))
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Pending,
    Observed,
    BeforeRename,
    Renamed,
    BeforeFeedback,
    FeedbackRemoved,
    Removed,
    Retiring,
    Immediate,
    Io(SlotOp, IoPoint),
    WindowTaken,
    PrefixWorker,
    PrefixReturned,
    MembersReady,
    BeforeInstall(usize),
    Installed(usize),
    BeforeDispatch(usize),
}

#[cfg(test)]
enum PrefixTrace {
    At(Step),
    Lookup {
        sid: String,
        window: u64,
        ids: Vec<String>,
        batch: bool,
    },
    Returned(bool),
    JoinFailed,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum IoPoint {
    BeforeCall,
    ReturnedOk,
    BeforeSync,
    AfterSync,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SlotOp {
    Rename,
    Feedback,
    Claimed,
}

#[cfg(test)]
type Action = Box<dyn FnOnce() -> anyhow::Result<()> + Send>;

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum LockEvent {
    Blocked((u64, u64)),
    Acquired((u64, u64)),
    Expired((u64, u64)),
    OtherError,
}

// Only armed for a particular inbound worker. Keep the original lock result
// separate from the checks *after* try_lock and from the public SLOT_ERROR.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum LockProof {
    Lost,
    Verified((u64, u64)),
    Failed(attachments::Failure),
    Fence((u64, u64)),
    Snapshot(Option<(u64, u64)>, bool),
    At(Step),
    Issue,
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct Breakpoint(
    std::sync::Mutex<Option<(Step, Action)>>,
    std::sync::Mutex<Option<i64>>,
    std::sync::Mutex<Vec<(SlotOp, IoPoint)>>,
    std::sync::Mutex<Vec<PrefixTrace>>,
    std::sync::Mutex<Option<std::sync::mpsc::Sender<LockEvent>>>,
    std::sync::Mutex<Vec<LockProof>>,
);

#[cfg(test)]
impl Breakpoint {
    fn proof(&self, event: LockProof) {
        if lock(&self.4).is_some() {
            lock(&self.5).push(event);
        }
    }

    fn set_now(&self, at: i64) {
        *lock(&self.1) = Some(at);
    }

    fn now(&self) -> i64 {
        (*lock(&self.1)).unwrap_or_else(ref_proto::now_ms)
    }

    fn io(&self, op: SlotOp, point: IoPoint) -> Result<(), attachments::Failure> {
        lock(&self.2).push((op, point));
        guard(self.hit(Step::Io(op, point)))
    }

    fn bind(self: &Arc<Self>, file: &mut StateFile, op: SlotOp) {
        let step = self.clone();
        file.bind_probe(move |point| step.io(op, point));
    }

    fn arm(&self, step: Step, action: impl FnOnce() -> anyhow::Result<()> + Send + 'static) {
        assert!(
            self.0
                .lock()
                .unwrap()
                .replace((step, Box::new(action)))
                .is_none()
        );
    }

    fn record(&self, event: PrefixTrace) {
        lock(&self.3).push(event);
    }

    fn hit(&self, step: Step) -> anyhow::Result<()> {
        if matches!(step, Step::Observed | Step::Renamed) {
            self.proof(LockProof::At(step));
        }
        if matches!(
            step,
            Step::WindowTaken
                | Step::PrefixWorker
                | Step::PrefixReturned
                | Step::MembersReady
                | Step::BeforeInstall(_)
                | Step::Installed(_)
                | Step::BeforeDispatch(_)
                | Step::Retiring
                | Step::Immediate
        ) {
            self.record(PrefixTrace::At(step));
        }
        let mut armed = self.0.lock().unwrap();
        if armed.as_ref().is_some_and(|(target, _)| step == *target) {
            let (_, action) = armed.take().unwrap();
            drop(armed);
            action()?;
        }
        Ok(())
    }
}

struct Seen<T> {
    file: StateFile,
    value: T,
    digest: [u8; 32],
}

struct Pair {
    resume: Option<Seen<UpdateResume>>,
    result: Option<Seen<UpdateResultFile>>,
}

type Delivery = (Option<Claimed>, Option<UpdateResultFile>);

// Accept omitted legacy defaults, but never silently drop unknown fields
// (in particular a future attachment reference in an expired payload).
fn known_fields(raw: &serde_json::Value, encoded: &serde_json::Value) -> bool {
    use serde_json::Value;
    match (raw, encoded) {
        (Value::Object(a), Value::Object(b)) => a
            .iter()
            .all(|(k, v)| b.get(k).is_some_and(|other| known_fields(v, other))),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| known_fields(x, y))
        }
        _ => raw == encoded,
    }
}

fn inline(image: &ref_proto::ImageData) -> bool {
    !image.data.is_empty() && image.id.is_none() && image.size.is_none()
}

fn omit_inline_nulls(raw: &mut serde_json::Value, image: &ref_proto::ImageData) {
    if inline(image)
        && let Some(obj) = raw.as_object_mut()
    {
        for key in ["id", "size"] {
            if obj.get(key).is_some_and(serde_json::Value::is_null) {
                obj.remove(key);
            }
        }
    }
}

// This is only the comparison tree. Decode from the original bytes and
// keep their digest; never admit a mixed legacy/manifest payload this way.
fn normalize_legacy_nulls(raw: &mut serde_json::Value, resume: &UpdateResume) {
    use ref_proto::Part;
    use serde_json::Value;

    if resume.pending_update_tool.is_some()
        || !resume.sessions.iter().flat_map(|s| &s.queue).all(|m| {
            m.parts.iter().all(|p| match p {
                Part::Text { .. } => true,
                Part::Image { image, .. } => {
                    matches!(m.source, MessageSource::Human) && inline(image)
                }
                _ => false,
            }) && m
                .goal_context
                .as_ref()
                .is_none_or(|g| g.images.iter().all(inline))
        })
    {
        return;
    }
    let Some(sessions) = raw.get_mut("sessions").and_then(Value::as_array_mut) else {
        return;
    };
    if sessions.len() != resume.sessions.len() {
        return;
    }
    for (s, session) in sessions.iter_mut().zip(&resume.sessions) {
        let Some(queue) = s.get_mut("queue").and_then(Value::as_array_mut) else {
            continue;
        };
        if queue.len() != session.queue.len() {
            return;
        }
        for (message, m) in queue.iter_mut().zip(&session.queue) {
            let Some(obj) = message.as_object_mut() else {
                return;
            };
            if m.goal_context.is_none() && obj.get("goal_context").is_some_and(Value::is_null) {
                obj.remove("goal_context");
            }
            if let Some(goal) = &m.goal_context
                && let Some(images) = obj
                    .get_mut("goal_context")
                    .and_then(|g| g.get_mut("images"))
                    .and_then(Value::as_array_mut)
            {
                if images.len() != goal.images.len() {
                    return;
                }
                for (raw, image) in images.iter_mut().zip(&goal.images) {
                    omit_inline_nulls(raw, image);
                }
            }
            let Some(parts) = obj.get_mut("parts").and_then(Value::as_array_mut) else {
                return;
            };
            if parts.len() != m.parts.len() {
                return;
            }
            for (raw, part) in parts.iter_mut().zip(&m.parts) {
                if let Part::Image { image, .. } = part
                    && raw.get("type").and_then(Value::as_str) == Some("image")
                {
                    omit_inline_nulls(raw, image);
                }
            }
        }
    }
}

impl Pair {
    fn validate(&self, now: i64, scope: &Scope, store: Option<&Store>) -> anyhow::Result<()> {
        if let Some(Seen { value: result, .. }) = &self.result {
            ensure!(
                !result.from_version.trim().is_empty()
                    && !result.to_version.trim().is_empty()
                    && result.created_at_ms <= now.saturating_add(MAX_FUTURE_SKEW_MS),
                SLOT_ERROR
            );
        }
        if let Some(Seen { value: resume, .. }) = &self.resume {
            ensure!(
                resume.created_at_ms <= now.saturating_add(MAX_FUTURE_SKEW_MS),
                SLOT_ERROR
            );
            let fresh = is_fresh(resume.created_at_ms, now);
            if let Some(Seen { value: result, .. }) = &self.result {
                ensure!(
                    result.from_version == resume.updated_from
                        && result.to_version == resume.updated_to
                        && result.created_at_ms >= resume.created_at_ms
                        && (!fresh || is_fresh(result.created_at_ms, now)),
                    SLOT_ERROR
                );
            }
            // An expired reference is not automatically disposable, even
            // with a matching depot and a still-valid manifest.
            validate(resume, scope, if fresh { store } else { None })?;
        }
        Ok(())
    }
}

enum Progress {
    Empty,
    Pending { file: StateFile, digest: [u8; 32] },
    Pair(Published),
    Unknown,
}

fn guard(check: anyhow::Result<()>) -> Result<(), attachments::Failure> {
    check.map_err(|_| attachments::Failure::Damaged)
}

struct Published {
    pending: StateFile,
    resume: StateFile,
    digest: [u8; 32],
}

struct PortableSlot {
    dir: Arc<StateDir>,
    lock: StateFile,
    published: Progress,
    #[cfg(test)]
    step: Arc<Breakpoint>,
}

impl PortableSlot {
    fn open(state_dir: &Path, create: bool) -> anyhow::Result<Option<Self>> {
        Self::open_inner(
            state_dir,
            create,
            #[cfg(test)]
            None,
        )
    }

    fn open_inner(
        state_dir: &Path,
        create: bool,
        #[cfg(test)] step: Option<&Breakpoint>,
    ) -> anyhow::Result<Option<Self>> {
        match state_dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder
                    .recursive(true)
                    .create(state_dir)
                    .map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
            }
            Ok(meta) if meta.is_dir() => {}
            _ => anyhow::bail!(SLOT_ERROR),
        }
        let dir = slot(attachments::state_dir(state_dir))?;
        #[cfg(test)]
        let tx = step.and_then(|s| lock(&s.4).clone());
        #[cfg(test)]
        let lost = std::cell::Cell::new(false);
        #[cfg(test)]
        let report = |id, result: &Result<(), std::fs::TryLockError>, last| {
            use std::fs::TryLockError::WouldBlock;
            let event = match (result, last) {
                (Ok(()), true) => LockEvent::Acquired(id),
                (Err(WouldBlock), false) => LockEvent::Blocked(id),
                (Err(WouldBlock), true) => LockEvent::Expired(id),
                _ => LockEvent::OtherError,
            };
            if let Some(tx) = &tx
                && tx.send(event).is_err()
            {
                lost.set(true);
            }
        };
        #[cfg(test)]
        let witness = tx.is_some().then_some(&report as &dyn Fn(_, &_, _));
        let held = dir.slot_lock(
            #[cfg(test)]
            witness,
        );
        #[cfg(test)]
        if let Some(step) = step {
            if lost.get() {
                step.proof(LockProof::Lost);
            }
            step.proof(match &held {
                Ok(file) => LockProof::Verified(file.test_id()),
                Err(error) => LockProof::Failed(*error),
            });
        }
        let lock = slot(held)?;
        let this = Self {
            dir,
            lock,
            published: Progress::Empty,
            #[cfg(test)]
            step: Arc::default(),
        };
        this.clear_fences_inner(
            #[cfg(test)]
            step,
        )?;
        Ok(Some(this))
    }

    fn scope(&self) -> Scope {
        Scope {
            directory: self.dir.id(),
            attempt: None,
        }
    }

    fn get(&self, name: &str) -> anyhow::Result<Option<StateFile>> {
        slot(self.lock.verify())?;
        slot(self.dir.slot_file(name))
    }

    fn clear_fences(&self) -> anyhow::Result<()> {
        self.clear_fences_inner(
            #[cfg(test)]
            None,
        )
    }

    fn clear_fences_inner(&self, #[cfg(test)] step: Option<&Breakpoint>) -> anyhow::Result<()> {
        ensure!(self.get(PENDING_FILE)?.is_none(), SLOT_ERROR);
        let claimed = self.get(CLAIMED_FILE)?;
        #[cfg(test)]
        if let (Some(step), Some(file)) = (step, &claimed) {
            step.proof(LockProof::Fence(file.test_id()));
        }
        ensure!(claimed.is_none(), SLOT_ERROR);
        Ok(())
    }

    fn absent(&self, names: &[&str]) -> anyhow::Result<()> {
        for name in names {
            ensure!(self.get(name)?.is_none(), SLOT_ERROR);
        }
        slot(self.lock.verify())
    }

    fn publish(&mut self, resume: &UpdateResume) -> anyhow::Result<()> {
        use attachments::SlotIssue;
        ensure!(matches!(self.published, Progress::Empty), SLOT_ERROR);
        self.clear_fences()?;
        self.absent(&[RESUME_FILE, RESULT_FILE])?;
        let bytes = serde_json::to_vec(resume).map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
        ensure!(bytes.len() as u64 <= MAX_RESUME, SLOT_ERROR);
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        let file = match self.dir.publish_slot(PENDING_FILE, &digest, || {
            guard(self.absent(&[RESUME_FILE, RESULT_FILE, CLAIMED_FILE]))
        }) {
            Ok(file) => file,
            Err(SlotIssue::Before(_)) => anyhow::bail!(SLOT_ERROR),
            Err(SlotIssue::Unknown) => {
                self.published = Progress::Unknown;
                anyhow::bail!(SLOT_ERROR)
            }
        };
        self.published = Progress::Pending { file, digest };
        #[cfg(test)]
        self.step.hit(Step::Pending)?;
        let Progress::Pending { file, .. } = &self.published else {
            unreachable!()
        };
        let pending_digest = Sha256::digest(digest).into();
        let resume = match self.dir.publish_slot(RESUME_FILE, &bytes, || {
            file.verify_bytes(32, &pending_digest)?;
            guard(self.absent(&[RESULT_FILE, CLAIMED_FILE]))
        }) {
            Ok(file) => file,
            Err(SlotIssue::Before(_)) => anyhow::bail!(SLOT_ERROR),
            Err(SlotIssue::Unknown) => {
                self.published = Progress::Unknown;
                anyhow::bail!(SLOT_ERROR)
            }
        };
        let Progress::Pending { file: pending, .. } =
            std::mem::replace(&mut self.published, Progress::Unknown)
        else {
            unreachable!()
        };
        self.published = Progress::Pair(Published {
            pending,
            resume,
            digest,
        });
        if self.verify_published().is_err() {
            self.published = Progress::Unknown;
            anyhow::bail!(SLOT_ERROR);
        }
        Ok(())
    }

    fn verify_published(&self) -> anyhow::Result<()> {
        let Progress::Pair(p) = &self.published else {
            anyhow::bail!(SLOT_ERROR)
        };
        slot(p.resume.verify_bytes(MAX_RESUME, &p.digest))?;
        slot(p.pending.verify_bytes(32, &Sha256::digest(p.digest).into()))?;
        self.absent(&[RESULT_FILE, CLAIMED_FILE])
    }

    fn discard(&mut self) -> anyhow::Result<()> {
        // Consume authorization even on failure. A later opener never adopts
        // a pending marker and a failed deletion is never retried by name.
        let (pending, digest) = match std::mem::replace(&mut self.published, Progress::Unknown) {
            Progress::Empty => return Ok(()),
            Progress::Unknown => anyhow::bail!(SLOT_ERROR),
            Progress::Pending { file, digest } => (file, digest),
            Progress::Pair(Published {
                pending,
                resume,
                digest,
            }) => {
                slot(resume.remove_seen(MAX_RESUME, &digest, || {
                    pending.verify_bytes(32, &Sha256::digest(digest).into())?;
                    guard(self.absent(&[RESULT_FILE, CLAIMED_FILE]))
                }))?;
                (pending, digest)
            }
        };
        slot(pending.remove_seen(32, &Sha256::digest(digest).into(), || {
            guard(self.absent(&[RESUME_FILE, RESULT_FILE, CLAIMED_FILE]))
        }))?;
        self.clear_fences()?;
        self.absent(&[RESUME_FILE, RESULT_FILE])
    }

    fn grant(&mut self) -> anyhow::Result<()> {
        if self.verify_published().is_err() {
            self.published = Progress::Unknown;
            anyhow::bail!(SLOT_ERROR);
        }
        let Progress::Pair(p) = std::mem::replace(&mut self.published, Progress::Unknown) else {
            anyhow::bail!(SLOT_ERROR)
        };
        slot(
            p.pending
                .remove_seen(32, &Sha256::digest(p.digest).into(), || {
                    p.resume.verify_bytes(MAX_RESUME, &p.digest)?;
                    guard(self.absent(&[RESULT_FILE, CLAIMED_FILE]))
                }),
        )?;
        slot(p.resume.verify_bytes(MAX_RESUME, &p.digest))?;
        self.absent(&[PENDING_FILE, RESULT_FILE, CLAIMED_FILE])
    }

    fn observe<T: serde::de::DeserializeOwned + Serialize>(
        &self,
        name: &str,
        normalize: impl FnOnce(&mut serde_json::Value, &T),
    ) -> anyhow::Result<Option<Seen<T>>> {
        let Some(file) = self.get(name)? else {
            return Ok(None);
        };
        let bytes = slot(file.read(MAX_RESUME))?;
        let digest = Sha256::digest(&bytes).into();
        let value: T = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
        let mut raw = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
        drop(bytes);
        normalize(&mut raw, &value);
        ensure!(
            known_fields(&raw, &serde_json::to_value(&value)?),
            SLOT_ERROR
        );
        Ok(Some(Seen {
            file,
            value,
            digest,
        }))
    }

    fn snapshot(&self) -> anyhow::Result<Pair> {
        self.clear_fences()?;
        let result = self.observe(RESULT_FILE, |_, _| {})?;
        let resume = self.observe(RESUME_FILE, normalize_legacy_nulls)?;
        #[cfg(test)]
        self.step.proof(LockProof::Snapshot(
            resume.as_ref().map(|s| s.file.test_id()),
            result.is_some(),
        ));
        #[cfg(test)]
        self.step.hit(Step::Observed)?;
        Ok(Pair { resume, result })
    }

    fn check_name<T>(&self, name: &str, seen: Option<&Seen<T>>) -> anyhow::Result<()> {
        match seen {
            Some(observed) => {
                slot(observed.file.verify_bytes(MAX_RESUME, &observed.digest))?;
                slot(self.lock.verify())
            }
            None => self.absent(&[name]),
        }
    }

    fn claim(
        &mut self,
        now: i64,
        store: Option<&Store>,
        owner: &RestoreOwner,
    ) -> anyhow::Result<Delivery> {
        let pair = self.snapshot()?;
        pair.validate(now, &self.scope(), store)?;
        #[cfg(test)]
        let step = self.step.clone();
        #[cfg(test)]
        let clock = || step.now();
        #[cfg(not(test))]
        let clock = ref_proto::now_ms;
        self.consume_seen(pair, now, Some(owner), clock)
    }

    fn consume_seen(
        &mut self,
        pair: Pair,
        now: i64,
        owner: Option<&RestoreOwner>,
        clock: impl Fn() -> i64,
    ) -> anyhow::Result<Delivery> {
        let Pair { mut resume, result } = pair;
        let created = resume.as_ref().map(|s| s.value.created_at_ms);
        let reported = result.as_ref().map(|s| s.value.created_at_ms);
        let fresh = created.is_some_and(|t| is_fresh(t, now));
        let report = reported.is_some_and(|t| is_fresh(t, now));
        // Never change from delivery to cleanup (or vice versa) mid-claim.
        let current = || -> anyhow::Result<()> {
            if let Some(owner) = owner {
                owner.check()?;
            }
            let at = clock();
            for (time, expected) in [(created, fresh), (reported, report)] {
                if let Some(t) = time {
                    ensure!(
                        t <= at.saturating_add(MAX_FUTURE_SKEW_MS) && is_fresh(t, at) == expected,
                        SLOT_ERROR
                    );
                }
            }
            Ok(())
        };
        self.clear_fences()?;
        self.check_name(RESULT_FILE, result.as_ref())?;
        self.check_name(RESUME_FILE, resume.as_ref())?;
        current()?;
        if let Some(owner) = owner
            && (resume.is_some() || result.is_some())
        {
            owner.remember(Incoming::Portable {
                resume: resume.as_ref().map(|a| Arc::new(a.value.clone())),
                feedback: result.as_ref().map(|r| Arc::new(r.value.clone())),
            })?;
        }
        let issue = || {
            if let Some(owner) = owner {
                owner.mark_issued();
            }
        };
        if let Some(mut seen) = resume.take() {
            #[cfg(test)]
            self.step.hit(Step::BeforeRename)?;
            #[cfg(test)]
            self.step.bind(&mut seen.file, SlotOp::Rename);
            seen.file = slot(seen.file.claim_seen(
                CLAIMED_FILE,
                MAX_RESUME,
                &seen.digest,
                || {
                    guard(self.check_name(RESULT_FILE, result.as_ref()))?;
                    guard(self.clear_fences())?;
                    guard(current())
                },
                issue,
            ))?;
            resume = Some(seen);
            #[cfg(test)]
            self.step.hit(Step::Renamed)?;
        }
        self.absent(&[RESUME_FILE, PENDING_FILE])?;
        self.check_name(CLAIMED_FILE, resume.as_ref())?;
        self.check_name(RESULT_FILE, result.as_ref())?;
        let feedback = if let Some(seen) = result {
            #[cfg(test)]
            self.step.hit(Step::BeforeFeedback)?;
            #[cfg(test)]
            let seen = {
                let mut seen = seen;
                self.step.bind(&mut seen.file, SlotOp::Feedback);
                seen
            };
            slot(seen.file.remove_seen_marked(
                MAX_RESUME,
                &seen.digest,
                || {
                    guard(self.check_name(CLAIMED_FILE, resume.as_ref()))?;
                    guard(self.absent(&[RESUME_FILE, PENDING_FILE]))?;
                    guard(current())
                },
                issue,
            ))?;
            #[cfg(test)]
            self.step.hit(Step::FeedbackRemoved)?;
            report.then_some(seen.value)
        } else {
            None
        };
        self.absent(&[RESUME_FILE, RESULT_FILE, PENDING_FILE])?;
        let payload = if let Some(seen) = resume {
            #[cfg(test)]
            let seen = {
                let mut seen = seen;
                self.step.bind(&mut seen.file, SlotOp::Claimed);
                seen
            };
            slot(seen.file.remove_seen_marked(
                MAX_RESUME,
                &seen.digest,
                || {
                    guard(self.absent(&[RESUME_FILE, RESULT_FILE, PENDING_FILE]))?;
                    guard(current())
                },
                issue,
            ))?;
            #[cfg(test)]
            self.step.hit(Step::Removed)?;
            fresh.then_some(seen.value)
        } else {
            None
        };
        self.clear_fences()?;
        self.absent(&[RESUME_FILE, RESULT_FILE])?;
        current()?;
        Ok((
            payload.map(|resume| Claimed {
                resume,
                scope: self.scope(),
                #[cfg(test)]
                step: self.step.clone(),
            }),
            feedback,
        ))
    }

    fn take_resume(
        &mut self,
        clock: impl Fn() -> i64,
        store: Option<&Store>,
    ) -> anyhow::Result<Option<Claimed>> {
        let pair = self.snapshot()?;
        ensure!(pair.result.is_none(), SLOT_ERROR);
        let now = clock();
        pair.validate(now, &self.scope(), store)?;
        Ok(self.consume_seen(pair, now, None, clock)?.0)
    }
}

pub fn write_resume(state_dir: &Path, resume: &UpdateResume) -> anyhow::Result<()> {
    let mut slot = PortableSlot::open(state_dir, true)?.context(SLOT_ERROR)?;
    validate(resume, &slot.scope(), None)?;
    if let Err(error) = slot.publish(resume) {
        slot.discard()?;
        return Err(error);
    }
    slot.grant()
}

pub fn write_result(state_dir: &Path, result: &UpdateResultFile) -> anyhow::Result<()> {
    let held = PortableSlot::open(state_dir, true)?.context(SLOT_ERROR)?;
    let data = serde_json::to_vec(result)?;
    ensure!(data.len() as u64 <= MAX_RESUME, SLOT_ERROR);
    let file = held
        .dir
        .publish_slot(RESULT_FILE, &data, || guard(held.clear_fences()))
        .map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
    slot(file.verify_bytes(MAX_RESUME, &Sha256::digest(data).into()))?;
    held.clear_fences()
}

fn is_fresh(created_at_ms: i64, now_ms: i64) -> bool {
    if created_at_ms > now_ms.saturating_add(MAX_FUTURE_SKEW_MS) {
        return false;
    }
    now_ms.saturating_sub(created_at_ms) <= RESUME_TTL_MS
}

#[cfg(test)]
fn claim_portable(
    state_dir: &Path,
    now: i64,
    store: Option<&Store>,
) -> anyhow::Result<Option<Claimed>> {
    let Some(mut slot) = PortableSlot::open(state_dir, false)? else {
        return Ok(None);
    };
    slot.take_resume(|| now, store)
}

pub fn consume_resume(state_dir: &Path) -> Option<UpdateResume> {
    consume_resume_with(state_dir, ref_proto::now_ms)
}

#[cfg(test)]
pub(crate) fn consume_resume_at(state_dir: &Path, now_ms: i64) -> Option<UpdateResume> {
    consume_resume_with(state_dir, || now_ms)
}

fn consume_resume_with(state_dir: &Path, clock: impl Fn() -> i64) -> Option<UpdateResume> {
    match PortableSlot::open(state_dir, false).and_then(|slot| match slot {
        Some(mut held) => held.take_resume(clock, None),
        None => Ok(None),
    }) {
        Ok(claim) => claim.map(|c| c.resume),
        Err(_) => {
            tracing::warn!("cannot claim update handoff");
            None
        }
    }
}

pub fn consume_result(state_dir: &Path) -> Option<UpdateResultFile> {
    consume_result_with(state_dir, ref_proto::now_ms)
}

#[cfg(test)]
pub(crate) fn consume_result_at(state_dir: &Path, now_ms: i64) -> Option<UpdateResultFile> {
    consume_result_with(state_dir, || now_ms)
}

fn consume_result_with(state_dir: &Path, clock: impl Fn() -> i64) -> Option<UpdateResultFile> {
    let consume = || -> anyhow::Result<Option<UpdateResultFile>> {
        let Some(mut slot) = PortableSlot::open(state_dir, false)? else {
            return Ok(None);
        };
        let pair = slot.snapshot()?;
        ensure!(pair.resume.is_none(), SLOT_ERROR);
        let now = clock();
        pair.validate(now, &slot.scope(), None)?;
        Ok(slot.consume_seen(pair, now, None, clock)?.1)
    };
    consume().unwrap_or_else(|_| {
        tracing::warn!("cannot claim update feedback");
        None
    })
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

fn settle_pending_update_tool(
    pt: &PendingUpdateTool,
    update_succeeded: bool,
    error_text: Option<&str>,
) -> (ToolState, ref_tools::ToolOutput) {
    if update_succeeded {
        return (
            ToolState::Done,
            ref_tools::ToolOutput::ok(format!(
                "Updated successfully from {} to {}.",
                pt.from_version,
                ref_proto::APP_VERSION
            )),
        );
    }
    let text = match error_text {
        Some(err) => format!(
            "Update from {} to {} failed: {err}",
            pt.from_version, pt.to_version
        ),
        None => format!(
            "Update from {} to {} did not complete; still running {}.",
            pt.from_version,
            pt.to_version,
            ref_proto::APP_VERSION
        ),
    };
    (ToolState::Error, ref_tools::ToolOutput::err(text))
}

fn queue_start(
    hub: &Hub,
    s: &Arc<Session>,
    st: &SessionState,
    entry: &SuspendedSession,
) -> Result<usize, String> {
    if !current(hub, s, st)
        || st.run.is_some()
        || st.handoff_queue.is_some()
        || st.text_base.conflicted()
        || hub.shutdown.is_cancelled()
        || !st.queue.is_empty()
    {
        return Err(SLOT_ERROR.into());
    }
    let ids: HashSet<_> = entry.queue.iter().map(|m| &m.id).collect();
    if ids.len() != entry.queue.len() {
        return Err(SLOT_ERROR.into());
    }
    let len = st.messages.len();
    let Some(first) = st.messages.iter().position(|m| ids.contains(&m.id)) else {
        return Ok(len);
    };
    let exact = len - first == entry.queue.len()
        && st.messages[first..]
            .iter()
            .zip(&entry.queue)
            .all(|(m, q)| crate::session::same_handoff_message(m, q));
    if !exact || first < st.writable_from().ok_or(SLOT_ERROR)? {
        return Err(SLOT_ERROR.into());
    }
    Ok(first)
}

// One snapshot for all inbound names of this member. Neither queue order
// nor the caller's message ID can be recovered from individual first hits.
async fn check_queue_prefix(
    hub: &Arc<Hub>,
    sid: &str,
    window: u64,
    entry: &SuspendedSession,
    pt: Option<&PendingUpdateTool>,
) -> Result<(), String> {
    if sid != entry.id || pt.is_some_and(|tool| tool.session_id != sid) {
        return Err(SLOT_ERROR.into());
    }
    let ids: Vec<_> = entry
        .queue
        .iter()
        .map(|m| m.id.clone())
        .chain(pt.map(|tool| tool.message_id.clone()))
        .collect();
    #[cfg(test)]
    let probe = hub.update.claim_step.clone();
    let check = move |store: &Store, sid: &str, ids: Vec<String>| {
        #[cfg(test)]
        probe.record(PrefixTrace::Lookup {
            sid: sid.into(),
            window,
            ids: ids.clone(),
            batch: true,
        });
        let result = store.check_prefix(sid, window, ids);
        #[cfg(test)]
        probe.record(PrefixTrace::Returned(result.is_ok()));
        result.map_err(|_| SLOT_ERROR.to_owned())
    };
    // Store validates the complete domain even when no read is needed.
    if window == 0 || ids.is_empty() {
        return check(&hub.store, sid, ids);
    }
    let store = hub.store.clone();
    let sid = sid.to_owned();
    #[cfg(test)]
    let worker = hub.update.claim_step.clone();
    tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        worker.hit(Step::PrefixWorker).map_err(|_| SLOT_ERROR)?;
        check(&store, &sid, ids)
    })
    .await
    .map_err(|_| {
        #[cfg(test)]
        hub.update.claim_step.record(PrefixTrace::JoinFailed);
        SLOT_ERROR.to_owned()
    })?
}

// Short-lived evidence for installation, not a write receipt or tool grant.
struct QueueCheck<'a> {
    session: Arc<Session>,
    base: Arc<crate::store::TextBase>,
    window: u64,
    last: Option<u64>,
    len: usize,
    first: usize,
    entry: &'a SuspendedSession,
    pt: Option<&'a PendingUpdateTool>,
    caller_index: Option<usize>,
}

async fn preflight_session<'a>(
    hub: &Arc<Hub>,
    entry: &'a SuspendedSession,
    pt: Option<&'a PendingUpdateTool>,
) -> Result<QueueCheck<'a>, String> {
    let session = if pt.is_some() {
        crate::ops::load_update_caller(hub, &entry.id).await?
    } else {
        crate::ops::get_or_load(hub, &entry.id).await?
    };
    let checked = {
        let st = session.lock();
        if session.id != entry.id || st.info.id != entry.id {
            return Err(SLOT_ERROR.into());
        }
        let first = queue_start(hub, &session, &st, entry)?;
        let caller_index = pt.and_then(|tool| match st.unique_mid(&tool.message_id) {
            Some(crate::session::MidLocation::Message(i)) => Some(i),
            _ => None,
        });
        QueueCheck {
            session: session.clone(),
            base: st.text_base.clone(),
            window: st.window_start_seq,
            last: st.last_run_id,
            len: st.messages.len(),
            first,
            entry,
            pt,
            caller_index,
        }
    };
    #[cfg(test)]
    hub.update
        .claim_step
        .hit(Step::WindowTaken)
        .map_err(|_| SLOT_ERROR)?;
    check_queue_prefix(hub, &session.id, checked.window, entry, pt).await?;
    #[cfg(test)]
    hub.update
        .claim_step
        .hit(Step::PrefixReturned)
        .map_err(|_| SLOT_ERROR)?;
    checked_start(hub, &checked, &session.lock())?;
    Ok(checked)
}

// Called only under the original session lock. Recheck even for an empty queue.
fn checked_start(hub: &Hub, checked: &QueueCheck<'_>, st: &SessionState) -> Result<usize, String> {
    let session = &checked.session;
    let entry = checked.entry;
    if session.id != entry.id
        || st.info.id != entry.id
        || !current(hub, session, st)
        || !hub
            .loadable_session(&entry.id)
            .is_ok_and(|s| s.is_some_and(|s| Arc::ptr_eq(&s, session)))
        || !Arc::ptr_eq(&checked.base, &st.text_base)
        || st.window_start_seq != checked.window
        || st.last_run_id != checked.last
        || st.messages.len() != checked.len
        || checked.window < checked.base.id_floor()
        || entry.queue.iter().any(|m| checked.base.ambiguous(&m.id))
    {
        return Err(SLOT_ERROR.into());
    }
    let writable = st.writable_from().ok_or(SLOT_ERROR)?;
    let first = queue_start(hub, session, st, entry)?;
    if first != checked.first || first < writable {
        return Err(SLOT_ERROR.into());
    }
    if let Some(tool) = checked.pt {
        let i = checked.caller_index.ok_or(SLOT_ERROR)?;
        if tool.session_id != entry.id
            || i < writable
            || st.unique_mid(&tool.message_id) != Some(crate::session::MidLocation::Message(i))
            || !pending_matches(st, tool, true)
        {
            return Err(SLOT_ERROR.into());
        }
    }
    Ok(first)
}

fn install_queue<'a>(
    hub: &Arc<Hub>,
    checked: &'a QueueCheck<'_>,
) -> Result<std::sync::MutexGuard<'a, SessionState>, String> {
    let session = &checked.session;
    let entry = checked.entry;
    let mut st = session.lock();
    let first = checked_start(hub, checked, &st)?;
    if !entry.queue.is_empty() {
        st.messages.truncate(first);
        st.queue.extend(entry.queue.iter().cloned());
        st.force_persist = true;
    }
    Ok(st)
}

fn install_claim(
    hub: &Arc<Hub>,
    checked: &QueueCheck<'_>,
    success: bool,
    error: Option<&str>,
) -> anyhow::Result<Option<crate::store::SaveWait>> {
    let mut st = install_queue(hub, checked).map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
    if let Some(pt) = checked.pt {
        // checked_start verified this writable tool slot under the same lock.
        let index = checked.caller_index.context(SLOT_ERROR)?;
        let (state, out) = settle_pending_update_tool(pt, success, error);
        crate::engine::finish_tool_part(&mut st.messages[index].parts[pt.part_index], state, out);
    } else if checked.entry.queue.is_empty() {
        return Ok(None);
    }
    let wait = crate::ops::enqueue_checked_locked(hub, &checked.session, &st, true, None)
        .map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
    if !checked.entry.queue.is_empty() {
        crate::engine::emit_queue(hub, &checked.session, &st);
    }
    Ok(Some(wait))
}

pub(crate) async fn load_suspended(
    hub: &Arc<Hub>,
    entry: SuspendedSession,
) -> Result<(Arc<Session>, ResumeKind), String> {
    // The last-open path carries no capability. Attachment queues require Claimed.
    if hub.shutdown.is_cancelled()
        || !hub.update.last_open_allowed()
        || !entry.queue.iter().all(attachments::valid_import)
    {
        return Err(SLOT_ERROR.into());
    }
    let checked = preflight_session(hub, &entry, None).await?;
    if hub.shutdown.is_cancelled() || !hub.update.last_open_allowed() {
        return Err(SLOT_ERROR.into());
    }
    {
        let st = install_queue(hub, &checked)?;
        if !entry.queue.is_empty() {
            if !crate::ops::persist_locked(hub, &checked.session, &st, true) {
                return Err(SLOT_ERROR.into());
            }
            crate::engine::emit_queue(hub, &checked.session, &st);
        }
    }
    Ok((checked.session, entry.kind))
}

/// Sends the reminder `kind` calls for, which starts a turn. A session that needs none only runs
/// when it has queued messages.
pub(crate) fn resume_by_kind(
    hub: &Arc<Hub>,
    session: &Arc<Session>,
    kind: ResumeKind,
    cause: RestartCause,
) {
    let text = match kind {
        ResumeKind::None => {
            if !session.lock().queue.is_empty() {
                crate::engine::resume_run(hub, session);
            }
            return;
        }
        ResumeKind::Continue => match cause {
            RestartCause::Update => UPDATE_CONTINUE_REMINDER.to_string(),
            RestartCause::Stopped => format!(
                "[Reminder] ref-server stopped while this session was working, and the session has been restored. {STOPPED_TOOLS_NOTE} Check the current state before you continue from where you left off."
            ),
        },
        ResumeKind::Reprompt { wait_kind, detail } => match cause {
            RestartCause::Update => format!(
                "[Reminder] This session was paused for a ref update restart while waiting for user input ({wait_kind}: {detail}). Re-issue the pending {wait_kind} request for confirmation without skipping it."
            ),
            RestartCause::Stopped => format!(
                "[Reminder] ref-server stopped while this session was waiting for user input ({wait_kind}: {detail}), and the session has been restored. {STOPPED_TOOLS_NOTE} Check the current state before you continue from where you left off. Re-issue the pending {wait_kind} request for confirmation without skipping it."
            ),
        },
    };
    let msg = user_message(MessageSource::Reminder, text, vec![]);
    crate::engine::submit(hub, session, msg);
}

// The manager retains only inert material. No edit guard, Hub or Claim:
// shutdown must still be able to drain after an interrupted restore.
#[derive(Default)]
pub(super) struct Recovery {
    incoming: std::sync::Mutex<Option<Incoming>>,
    issued: AtomicBool,
}

enum Incoming {
    Portable {
        resume: Option<Arc<UpdateResume>>,
        feedback: Option<Arc<UpdateResultFile>>,
    },
    #[cfg(windows)]
    Managed {
        resume: Arc<UpdateResume>,
        feedback: Arc<ManagedResult>,
    },
}

impl Incoming {
    fn has_material(&self) -> bool {
        match self {
            Self::Portable { resume, feedback } => resume.is_some() || feedback.is_some(),
            #[cfg(windows)]
            Self::Managed { resume, feedback } => {
                feedback.from_version == resume.updated_from
                    && feedback.to_version == resume.updated_to
            }
        }
    }
}

enum Admission {
    Owner(Arc<RestoreOwner>),
    Other,
    Missed,
    Blocked,
}

struct RestoreOwner {
    hub: Arc<Hub>,
    _edit: Arc<tokio::sync::OwnedRwLockWriteGuard<()>>,
    // Fields drop in declaration order. Keep the tail alive until after
    // releasing the write ticket; nobody upgrades its weak reference.
    _tail: Arc<()>,
    recovery: Arc<Recovery>,
    id: Arc<()>,
    settled: AtomicBool,
}

impl RestoreOwner {
    fn blocked(hub: &Hub) -> bool {
        hub.shutdown.is_cancelled()
            || hub.update.departing.load(Ordering::Acquire)
            || hub.update.quarantined.load(Ordering::Acquire)
    }

    fn begin(hub: &Arc<Hub>) -> Admission {
        let update = &hub.update;
        let epoch = {
            let state = lock(&update.state);
            if Self::blocked(hub) {
                return Admission::Blocked;
            }
            if state.restore_id.is_some() || state.restore_tail.strong_count() != 0 {
                return Admission::Other;
            }
            state.restore_epoch.clone()
        };
        let edit = update.begin_handoff().ok();
        Self::admit(hub, epoch, edit)
    }

    fn admit(
        hub: &Arc<Hub>,
        epoch: Arc<()>,
        edit: Option<tokio::sync::OwnedRwLockWriteGuard<()>>,
    ) -> Admission {
        let update = &hub.update;
        let occupied = lock(&update.recovery).is_some();
        let id = Arc::new(());
        let tail = Arc::new(());
        {
            let mut state = lock(&update.state);
            if Self::blocked(hub) {
                return Admission::Blocked;
            }
            if state.restore_id.is_some()
                || state.restore_tail.strong_count() != 0
                || !Arc::ptr_eq(&epoch, &state.restore_epoch)
            {
                return Admission::Other;
            }
            if occupied {
                update.quarantined.store(true, Ordering::Release);
                return Admission::Blocked;
            }
            // A managed startup preset is not an owner. Only a real task
            // or a failed ticket acquisition prevents this generation.
            if edit.is_none()
                || super::UpdateManager::is_busy_phase(state.phase)
                || state.phase == ref_proto::UpdatePhase::Checking
            {
                state.restore_notice = Some(RestoreNotice::Missed);
                return Admission::Missed;
            }
            state.restore_epoch = Arc::new(());
            state.restore_tail = Arc::downgrade(&tail);
            state.restoring = true;
            state.restore_id = Some(id.clone());
        }
        let recovery = Arc::new(Recovery::default());
        *lock(&update.recovery) = Some(recovery.clone());
        Admission::Owner(Arc::new(Self {
            hub: hub.clone(),
            _edit: Arc::new(edit.expect("admitted with write ticket")),
            _tail: tail,
            recovery,
            id,
            settled: AtomicBool::new(false),
        }))
    }

    fn worker_failed(&self, _: tokio::task::JoinError) -> anyhow::Error {
        self.hub.update.quarantined.store(true, Ordering::Release);
        anyhow::anyhow!(SLOT_ERROR)
    }

    fn check(&self) -> anyhow::Result<()> {
        let update = &self.hub.update;
        ensure!(
            !self.hub.shutdown.is_cancelled()
                && !update.quarantined.load(Ordering::Acquire)
                && !update.departing.load(Ordering::Acquire)
                && !self.settled.load(Ordering::Acquire),
            SLOT_ERROR
        );
        ensure!(
            lock(&update.recovery)
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(r, &self.recovery)),
            SLOT_ERROR
        );
        let state = lock(&update.state);
        ensure!(
            state.restoring
                && state
                    .restore_id
                    .as_ref()
                    .is_some_and(|id| Arc::ptr_eq(id, &self.id)),
            SLOT_ERROR
        );
        Ok(())
    }

    fn remember(&self, material: Incoming) -> anyhow::Result<()> {
        ensure!(material.has_material(), SLOT_ERROR);
        self.check()?;
        let mut incoming = lock(&self.recovery.incoming);
        ensure!(incoming.is_none(), SLOT_ERROR);
        *incoming = Some(material);
        Ok(())
    }

    // Monotone for the whole claim, including subsequent cleanup. Even a
    // failed syscall does not prove it was safe to reuse this material.
    fn mark_issued(&self) {
        self.recovery.issued.store(true, Ordering::Release);
        #[cfg(test)]
        self.hub.update.claim_step.proof(LockProof::Issue);
    }

    fn finish(&self, complete: bool) {
        let update = &self.hub.update;
        let pending = update.quarantined.load(Ordering::Acquire)
            || update.departing.load(Ordering::Acquire)
            || (!complete && self.recovery.issued.load(Ordering::Acquire));
        if pending {
            update.quarantined.store(true, Ordering::Release);
        }
        // The write ticket is still exclusive. No other flight can take either slot.
        if !lock(&update.recovery)
            .as_ref()
            .is_some_and(|r| Arc::ptr_eq(r, &self.recovery))
        {
            update.quarantined.store(true, Ordering::Release);
            return;
        }
        {
            let mut state = lock(&update.state);
            if !state.restoring
                || !state
                    .restore_id
                    .as_ref()
                    .is_some_and(|id| Arc::ptr_eq(id, &self.id))
            {
                update.quarantined.store(true, Ordering::Release);
                return;
            }
            if pending {
                state.phase = ref_proto::UpdatePhase::Error;
                state.error = Some(SLOT_ERROR.into());
            }
            state.restore_notice = (!pending && !complete).then_some(RestoreNotice::Before);
            state.restore_epoch = Arc::new(());
            state.restore_id = None;
            state.restoring = false;
        }
        if !pending {
            let released = lock(&update.recovery).take();
            drop(released);
        }
        self.settled.store(true, Ordering::Release);
        self.hub.broadcast_update_status(&update.status_for(true));
    }
}

impl Drop for RestoreOwner {
    fn drop(&mut self) {
        if !self.settled.load(Ordering::Acquire) {
            self.hub.update.quarantined.store(true, Ordering::Release);
        }
    }
}

/// Managed startup publishes its instance first: the helper cannot provide
/// restart feedback until it has verified that exact instance.
pub async fn restore_after_update(hub: &Arc<Hub>) {
    let owner = match RestoreOwner::begin(hub) {
        Admission::Owner(owner) => owner,
        Admission::Other => return,
        Admission::Missed => {
            tracing::warn!("update handoff not inspected: restore admission busy");
            hub.broadcast_update_status(&hub.update.status_for(true));
            return;
        }
        Admission::Blocked => {
            tracing::warn!("update restore blocked");
            return;
        }
    };
    // The public waiter can detach, but cannot orphan a blocking claim.
    if tokio::spawn(async move {
        let complete = restore_owned(owner.clone()).await.is_ok();
        owner.finish(complete);
    })
    .await
    .is_err()
    {
        tracing::error!("update restore task did not complete");
    }
}

async fn restore_owned(owner: Arc<RestoreOwner>) -> anyhow::Result<()> {
    owner.check()?;
    let hub = &owner.hub;
    let Some(state_dir) = hub.opts.state_dir.as_deref() else {
        #[cfg(windows)]
        ensure!(matches!(hub.update.checked_scope(), Ok(None)), SLOT_ERROR);
        return Ok(());
    };
    #[cfg(windows)]
    match attempt(hub, state_dir)? {
        None => return Ok(()),
        Some((dir, Some(last))) => return restore_managed(&owner, &dir, &last).await,
        Some((_, None)) => {}
    }
    let dir = state_dir.to_owned();
    let store = hub.store.clone();
    let held = owner.clone();
    let (claim, update_err) = tokio::task::spawn_blocking(move || {
        held.check()?;
        match PortableSlot::open_inner(
            &dir,
            false,
            #[cfg(test)]
            Some(&held.hub.update.claim_step),
        )? {
            Some(mut slot) => {
                #[cfg(test)]
                {
                    slot.step = held.hub.update.claim_step.clone();
                }
                #[cfg(test)]
                let now = slot.step.now();
                #[cfg(not(test))]
                let now = ref_proto::now_ms();
                slot.claim(now, Some(&store), &held)
            }
            None => Ok((None, None)),
        }
    })
    .await
    .map_err(|e| owner.worker_failed(e))??;
    owner.check()?;
    let error_text = update_err.as_ref().map(|r| r.error.clone());
    let had_error = if let Some(res) = update_err {
        tracing::warn!("previous update reported an error");
        hub.update.set_post_update_error(res.error);
        true
    } else {
        false
    };

    let Some(resume) = claim else {
        return Ok(());
    };

    let update_succeeded =
        should_mark_just_updated(had_error, ref_proto::APP_VERSION, &resume.resume.updated_to);
    restore_sessions(&owner, resume, update_succeeded, error_text).await
}

#[cfg(windows)]
async fn restore_managed(
    flight: &Arc<RestoreOwner>,
    dir: &Path,
    last: &Outcome,
) -> anyhow::Result<()> {
    let hub = &flight.hub;
    let owner = hub
        .update
        .checked_scope()
        .map_err(anyhow::Error::msg)?
        .context("installation changed")?;
    let store = hub.store.clone();
    let (directory, outcome) = (dir.to_owned(), last.clone());
    let held = flight.clone();
    let runtime = tokio::runtime::Handle::current();
    let Some((resume, result)) = tokio::task::spawn_blocking(move || {
        held.check()?;
        runtime.block_on(claim_managed(
            &directory,
            &owner,
            &outcome,
            Some(&store),
            &held,
        ))
    })
    .await
    .map_err(|e| flight.worker_failed(e))??
    else {
        return Ok(());
    };
    flight.check()?;
    let success = restart_succeeded(
        last,
        &result,
        ref_proto::APP_VERSION,
        &resume.resume.updated_to,
    );
    let error = if success {
        None
    } else {
        let message = result
            .error
            .clone()
            .unwrap_or_else(|| "Automatic restart not confirmed for this instance".into());
        hub.update.set_post_update_error(message.clone());
        Some(message)
    };
    restore_sessions(flight, resume, success, error).await
}

async fn restore_sessions(
    owner: &Arc<RestoreOwner>,
    claim: Claimed,
    update_succeeded: bool,
    error_text: Option<String>,
) -> anyhow::Result<()> {
    let hub = &owner.hub;
    let resume = &claim.resume;
    let pending = resume.pending_update_tool.as_ref();
    let mut loaded = Vec::with_capacity(resume.sessions.len());
    for entry in &resume.sessions {
        owner.check()?;
        let pt = pending.filter(|t| t.session_id == entry.id);
        let checked = preflight_session(hub, entry, pt).await;
        owner.check()?;
        loaded.push(checked.map_err(|_| anyhow::anyhow!(SLOT_ERROR))?);
    }
    #[cfg(test)]
    hub.update.claim_step.hit(Step::MembersReady)?;
    // A later load may have invalidated an earlier winner. Reject before
    // changing any member, then check again at each actual installation.
    for checked in &loaded {
        owner.check()?;
        checked_start(hub, checked, &checked.session.lock())
            .map_err(|_| anyhow::anyhow!(SLOT_ERROR))?;
    }
    let mut receipts = Vec::new();
    for (_index, checked) in (0..).zip(&loaded) {
        owner.check()?;
        #[cfg(test)]
        hub.update.claim_step.hit(Step::BeforeInstall(_index))?;
        if let Some(wait) = install_claim(hub, checked, update_succeeded, error_text.as_deref())? {
            receipts.push(wait);
        }
        #[cfg(test)]
        hub.update.claim_step.hit(Step::Installed(_index))?;
    }
    // No member may start a run on the strength of enqueue alone.
    if !receipts.is_empty() {
        let committed = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + crate::ops::SESSION_STOP_WAIT;
            receipts.into_iter().all(|wait| {
                matches!(
                    wait.wait(deadline.saturating_duration_since(std::time::Instant::now())),
                    Ok(crate::store::SaveResult::Committed)
                )
            })
        })
        .await
        .context(SLOT_ERROR)?;
        ensure!(committed, SLOT_ERROR);
    }
    for (_index, checked) in (0..).zip(loaded) {
        owner.check()?;
        let session = &checked.session;
        ensure!(!session.lock().text_base.conflicted(), SLOT_ERROR);
        #[cfg(test)]
        hub.update.claim_step.hit(Step::BeforeDispatch(_index))?;
        if let Some(pt) = checked.pt {
            let part = {
                let st = session.lock();
                let index = checked.caller_index.context(SLOT_ERROR)?;
                let message = st
                    .messages
                    .get(index)
                    .filter(|m| m.id == pt.message_id)
                    .context(SLOT_ERROR)?;
                message
                    .parts
                    .get(pt.part_index)
                    .context(SLOT_ERROR)?
                    .clone()
            };
            hub.emit(
                &session.id,
                ref_proto::SessionEvent::Part {
                    message_id: pt.message_id.clone(),
                    index: pt.part_index,
                    part,
                },
            );
            crate::engine::resume_run(hub, session);
        } else {
            resume_by_kind(
                hub,
                session,
                checked.entry.kind.clone(),
                RestartCause::Update,
            );
        }
    }
    owner.check()?;
    let from = resume.updated_from.clone();
    if resume.sessions.iter().any(|s| !s.queue.is_empty()) {
        retire_owned(owner, claim).await?;
    }
    owner.check()?;
    if update_succeeded {
        hub.update.set_just_updated_from(Some(from));
    }
    Ok(())
}

async fn retire_owned(owner: &Arc<RestoreOwner>, claim: Claimed) -> anyhow::Result<()> {
    let held = owner.clone();
    tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        held.hub.update.claim_step.hit(Step::Retiring)?;
        held.check()?;
        // Store::call waits synchronously for the actual command reply.
        attachments::retire_handoff(&held.hub.store, claim).map_err(|_| anyhow::anyhow!(SLOT_ERROR))
    })
    .await
    .map_err(|e| owner.worker_failed(e))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{PendingPerm, PendingQuestion};
    use ref_config::Config;
    use ref_proto::{
        Part, PermissionRequest, Question, QuestionRequest, Role, SessionInfo, UpdatePhase,
    };
    use serde_json::json;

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

    fn test_session(
        id: &str,
        cwd: &str,
        status: SessionStatus,
        messages: Vec<Message>,
    ) -> Arc<Session> {
        Session::new(
            SessionInfo {
                id: id.into(),
                name: id.into(),
                title: String::new(),
                agent: "ref".into(),
                model: ref_proto::ModelRef::default(),
                cwd: cwd.into(),
                created_at: 0,
                updated_at: 0,
                status,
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
            messages,
            Arc::new(Config::default()),
            false,
            false,
        )
    }

    fn pair(now: i64) -> (UpdateResume, UpdateResultFile) {
        let resume = UpdateResume {
            created_at_ms: now,
            updated_from: "1".into(),
            updated_to: ref_proto::APP_VERSION.into(),
            sessions: vec![],
            pending_update_tool: None,
        };
        let result = UpdateResultFile {
            created_at_ms: now,
            from_version: resume.updated_from.clone(),
            to_version: resume.updated_to.clone(),
            error: "failed".into(),
        };
        (resume, result)
    }

    fn receiver(dir: &Path) -> Arc<Hub> {
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.is_mock = true;
        opts.state_dir = Some(dir.into());
        Hub::new(opts)
    }

    const WAIT: std::time::Duration = std::time::Duration::from_secs(15);

    // The blocking worker only signals and waits. Fixture failures must not
    // be returned to the claimant as if it had detected a bad handoff.
    async fn at_step<T>(hub: &Arc<Hub>, step: Step, action: impl FnOnce() -> T) -> T {
        let (hit, reached) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (done, completed) = tokio::sync::oneshot::channel();
        hub.update.claim_step.arm(step, move || {
            let _ = hit.send(());
            let _ = done.send(wait.recv_timeout(WAIT).is_ok());
            Ok(())
        });
        let h = hub.clone();
        let mut task = tokio::spawn(async move { restore_after_update(&h).await });
        tokio::select! {
            r = tokio::time::timeout(WAIT, reached) => r.unwrap().unwrap(),
            _ = &mut task => panic!("claim missed breakpoint"),
        }
        let evidence = action();
        release.send(()).unwrap();
        assert!(
            tokio::time::timeout(WAIT, completed)
                .await
                .unwrap()
                .unwrap()
        );
        tokio::time::timeout(WAIT, task).await.unwrap().unwrap();
        evidence
    }

    use crate::store::w3_db;
    use ref_proto::{ServerFrame, SessionEvent};
    use std::sync::atomic::AtomicUsize;

    // Separate generations, one private root. Do not authorize cleanup on a
    // lost driver, unclosed connection or unobserved Store retirement.
    struct Lab {
        dir: PathBuf,
        config: Config,
        data_id: (u64, u64),
        route_failed: Arc<AtomicBool>,
        accepted: Arc<AtomicUsize>,
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        model: tokio::task::JoinHandle<()>,
        active: crate::ops::tests::TaskMark,
        _root: crate::ops::tests::FixtureHub,
    }

    #[derive(PartialEq, Eq)]
    enum PtWire {
        Caller { queued: bool, feedback: bool },
        Peer,
        Other,
    }

    // Independent of settlement and conversion. Chat transmits the result
    // text, not the internal is_error bit.
    fn pt_output(feedback: bool) -> String {
        let target = ref_proto::APP_VERSION;
        if feedback {
            format!("Update from 1 to {target} failed: failed")
        } else {
            format!("Updated successfully from 1 to {target}.")
        }
    }

    fn pt_wire(body: &serde_json::Value) -> PtWire {
        let Some((system, messages)) = body["messages"].as_array().and_then(|v| v.split_first())
        else {
            return PtWire::Other;
        };
        if system["role"] != "system" {
            return PtWire::Other;
        }
        if messages == [json!({"role":"user", "content":"prompt\n\npeer-w"})] {
            return PtWire::Peer;
        }
        let [summary, call, result, tail @ ..] = messages else {
            return PtWire::Other;
        };
        if *summary != json!({"role":"user", "content":"prompt"})
            || *call
                != json!({"role":"assistant", "content":null, "tool_calls":[{
                    "id":"tool", "type":"function",
                    "function":{"name":"ref_update", "arguments":r#"{"action":"apply"}"#}
                }]})
            || !(tail.is_empty() || tail == [json!({"role":"user", "content":"caller-u"})])
        {
            return PtWire::Other;
        }
        for feedback in [false, true] {
            if *result
                == json!({"role":"tool", "tool_call_id":"tool", "content":pt_output(feedback)})
            {
                return PtWire::Caller {
                    queued: !tail.is_empty(),
                    feedback,
                };
            }
        }
        PtWire::Other
    }

    impl Lab {
        async fn new() -> Self {
            Self::with_pt_probe(None).await
        }

        async fn with_pt_probe(tx: Option<tokio::sync::mpsc::Sender<(String, PtWire)>>) -> Self {
            use ref_config::{AgentConfig, ModelConfig, ProviderConfig};
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (root, _) = crate::ops::tests::fixture(false).await;
            let active = root.task();
            let dir = root.opts.data_dir.join(crate::util::random_hex(32));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            assert!(builder.create(&dir).is_ok() && builder.create(dir.join("data")).is_ok());
            // Check both original leaves before resolving names (including reparse points).
            let state_id = attachments::state_dir(&dir)
                .unwrap_or_else(|_| panic!("private state"))
                .id();
            let raw = dir.join("data");
            let data_id = attachments::state_dir(&raw)
                .unwrap_or_else(|_| panic!("private data"))
                .id();
            let dir = dunce::canonicalize(&dir).unwrap_or_else(|_| panic!("canonical state"));
            let data = dunce::canonicalize(&raw).unwrap_or_else(|_| panic!("canonical data"));
            assert!(
                data.is_absolute()
                    && data.is_dir()
                    && data
                        .to_str()
                        .is_some_and(|s| Path::new(s).as_os_str() == data.as_os_str()),
                "data spelling"
            );
            assert!(
                data.as_os_str() == dir.join("data").as_os_str()
                    && state_id.0 == data_id.0
                    && attachments::state_dir(&dir)
                        .unwrap_or_else(|_| panic!("state"))
                        .id()
                        == state_id
                    && attachments::state_dir(&data)
                        .unwrap_or_else(|_| panic!("data"))
                        .id()
                        == data_id,
                "private identity"
            );
            assert!(
                builder.create(dir.join(".git")).is_ok(),
                "fallback boundary"
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .unwrap_or_else(|_| panic!("loopback"));
            let mut config = Config {
                default_agent: "build".into(),
                model: ref_proto::ModelRef::parse("mock/m"),
                project_root: Some(data),
                proxy: ref_config::ProxyConfig::Direct,
                ..Default::default()
            };
            config.agents.insert(
                "build".into(),
                AgentConfig {
                    name: "build".into(),
                    creatable: true,
                    ..Default::default()
                },
            );
            let mut provider = ProviderConfig {
                id: "mock".into(),
                name: "Mock".into(),
                api: Some("chat".into()),
                base_url: Some(format!(
                    "http://{}",
                    listener.local_addr().unwrap_or_else(|_| panic!("address"))
                )),
                api_key: Some("test".into()),
                proxy: ref_config::ProxyConfig::Direct,
                ..Default::default()
            };
            provider.models.insert(
                "m".into(),
                ModelConfig {
                    key: "m".into(),
                    id: "m".into(),
                    name: "Mock".into(),
                    context: 128_000,
                    ..Default::default()
                },
            );
            config.providers.insert("mock".into(), provider);
            let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
            let received = requests.clone();
            let accepted = Arc::new(AtomicUsize::new(0));
            let connections = accepted.clone();
            let model = tokio::spawn(async move {
                loop {
                    let (mut stream, _) =
                        listener.accept().await.unwrap_or_else(|_| panic!("accept"));
                    connections.fetch_add(1, Ordering::SeqCst);
                    let mut bytes = Vec::new();
                    let end = loop {
                        assert!(
                            bytes.len() < 65536
                                && stream.read_buf(&mut bytes).await.is_ok_and(|n| n > 0)
                        );
                        if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                    };
                    assert!(end <= 65536, "header size");
                    let mut lines = std::str::from_utf8(&bytes[..end - 4])
                        .unwrap_or_else(|_| panic!("headers"))
                        .split("\r\n");
                    assert!(
                        lines.next() == Some("POST /chat/completions HTTP/1.1"),
                        "chat route"
                    );
                    let mut len = None;
                    let mut sid = None;
                    for line in lines {
                        let (name, value) = line.split_once(':').expect("header");
                        let value = value.trim_matches([' ', '\t']);
                        if name.eq_ignore_ascii_case("content-length") {
                            assert!(len.is_none(), "duplicate length");
                            len = Some(value.parse::<usize>().unwrap_or_else(|_| panic!("length")));
                        } else if name.eq_ignore_ascii_case("x-session-id") {
                            assert!(
                                sid.is_none() && crate::store::valid_id(value),
                                "session header"
                            );
                            sid = Some(value.to_owned());
                        }
                    }
                    let sid = sid.expect("missing session header");
                    let len = len.expect("missing length");
                    assert!(len < 8 << 20 && bytes.len() <= end + len);
                    let read = bytes.len();
                    bytes.resize(end + len, 0);
                    assert!(stream.read_exact(&mut bytes[read..]).await.is_ok());
                    let body: serde_json::Value =
                        serde_json::from_slice(&bytes[end..]).unwrap_or_else(|_| panic!("request"));
                    assert!(body["messages"].is_array() && body["model"] == "m");
                    let observation = tx.as_ref().map(|_| (sid.clone(), pt_wire(&body)));
                    let reply = concat!(
                        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"done\"}}]}\n\n",
                        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n",
                    );
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    assert!(stream.write_all(response.as_bytes()).await.is_ok());
                    lock(&received).push(sid);
                    if let (Some(tx), Some(frame)) = (&tx, observation) {
                        assert!(tx.try_send(frame).is_ok(), "result probe delivery");
                    }
                }
            });
            Self {
                dir,
                config,
                data_id,
                route_failed: Arc::new(AtomicBool::new(false)),
                accepted,
                requests,
                model,
                active,
                _root: root,
            }
        }

        fn open(&self, mode: &str) -> (Arc<Hub>, w3_db::Watch) {
            let data = self.config.project_root.clone().expect("pinned root");
            assert!(
                attachments::state_dir(&data)
                    .unwrap_or_else(|_| panic!("reopen data"))
                    .id()
                    == self.data_id
                    && dunce::canonicalize(&data).is_ok_and(|p| p.as_os_str() == data.as_os_str()),
                "data drift"
            );
            let mut opts = crate::HubOptions::new(data.clone());
            opts.is_mock = true;
            opts.home = None;
            opts.config_dir = None;
            opts.sandbox_cwd = Some(data.clone());
            opts.state_dir = Some(self.dir.clone());
            opts.retry_limit = Some(1);
            let cfg = self.config.clone();
            let failed = self.route_failed.clone();
            let expected = data.clone();
            opts.config_loader = Arc::new(move |cwd| {
                if cwd.as_os_str() != expected.as_os_str() {
                    failed.store(true, Ordering::SeqCst);
                    panic!("unexpected fixture cwd");
                }
                cfg.clone()
            });
            let marker = data.join("attachments/.store-id");
            let hidden = self.dir.join("hidden");
            if mode == "degraded" {
                assert!(std::fs::rename(&marker, &hidden).is_ok());
            }
            let _lease = (mode == "text").then(|| {
                let f = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(data.join(".attachments.lock"))
                    .unwrap_or_else(|_| panic!("lease"));
                assert!(f.try_lock().is_ok());
                f
            });
            let watch = w3_db::arm(&data).expect("watch");
            let hub = Hub::new(opts);
            assert!(hub.store.reference_lease() == Ok(mode != "text"));
            assert!(hub.store.attachments().is_ok() == (mode == "shared"));
            if mode == "degraded" {
                assert!(std::fs::rename(hidden, marker).is_ok());
            }
            drop(_lease);
            assert!(hub.store.reference_lease() == Ok(mode != "text"));
            assert!(hub.store.attachments().is_ok() == (mode == "shared"));
            (hub, watch)
        }

        async fn finish(self, requests: usize) {
            assert_eq!(self.reap().await.len(), requests);
        }

        async fn expect_members(self, ids: &[&str]) {
            let mut actual = self.reap().await;
            let mut expected = ids.to_vec();
            actual.sort_unstable();
            expected.sort_unstable();
            assert!(
                actual.iter().map(String::as_str).eq(expected),
                "request members"
            );
        }

        async fn reap(self) -> Vec<String> {
            self.model.abort();
            assert!(
                tokio::time::timeout(WAIT, self.model)
                    .await
                    .is_ok_and(|r| r.is_err_and(|e| e.is_cancelled()))
            );
            assert!(!self.route_failed.load(Ordering::SeqCst), "fixture route");
            let requests = std::mem::take(&mut *lock(&self.requests));
            assert_eq!(
                self.accepted.load(Ordering::SeqCst),
                requests.len(),
                "unfinished request"
            );
            self.active.reaped();
            requests
        }
    }

    fn check_lab_route(hub: &Hub, st: &SessionState) {
        let opts = &hub.opts;
        let data = opts.data_dir.as_os_str();
        let cfg = &st.cfg;
        assert!(
            opts.is_mock
                && opts.home.is_none()
                && opts.config_dir.is_none()
                && opts.retry_limit == Some(1)
                && opts.sandbox_cwd.as_deref().map(Path::as_os_str) == Some(data)
                && cfg.project_root.as_deref().map(Path::as_os_str) == Some(data)
                && Path::new(&st.info.cwd).as_os_str() == data,
            "fixture root"
        );
        assert!(
            cfg.mcp.is_empty()
                && cfg.instructions.is_empty()
                && cfg.config_dirs.is_empty()
                && cfg.global_config_dirs.is_empty()
                && cfg.skill_paths.is_empty()
                && st.info.goal.is_none()
                && cfg.small_model.is_none()
                && cfg.proxy == ref_config::ProxyConfig::Direct,
            "discovery"
        );
        assert!(
            cfg.agents.len() == 1
                && cfg.default_agent == "build"
                && st.info.agent == "build"
                && cfg
                    .agents
                    .get("build")
                    .is_some_and(|a| a.prompt.is_empty() && a.options.is_empty())
                && cfg.model == ref_proto::ModelRef::parse("mock/m")
                && cfg.model.as_ref() == Some(&st.info.model),
            "fixture agent"
        );
        let p = cfg.providers.get("mock").expect("fixture provider");
        assert!(
            cfg.providers.len() == 1
                && p.api.as_deref() == Some("chat")
                && p.api_key.as_deref() == Some("test")
                && p.base_url
                    .as_deref()
                    .and_then(|url| url.strip_prefix("http://127.0.0.1:"))
                    .is_some_and(|port| port.parse::<u16>().is_ok_and(|n| n != 0))
                && p.proxy == ref_config::ProxyConfig::Direct
                && p.env.is_empty()
                && p.headers.is_empty()
                && p.options.is_empty()
                && p.models.len() == 1
                && p.models
                    .get("m")
                    .is_some_and(|m| m.id == "m" && m.headers.is_empty() && m.options.is_empty()),
            "fixture model"
        );
    }

    fn sentinels(lab: &Lab) {
        use std::io::Write as _;
        for (dir, name) in [
            (&lab.dir, "outer"),
            (lab.config.project_root.as_ref().expect("data"), "inner"),
        ] {
            let mut skill = dir.join(".agents");
            for part in ["skills", name, "SKILL.md"] {
                assert!(std::fs::create_dir(&skill).is_ok(), "skill dir");
                skill.push(part);
            }
            for (path, body) in [
                (dir.join("AGENTS.md"), format!("lab-{name}-rule")),
                (
                    skill,
                    format!("---\nname: {name}\ndescription: lab-{name}-skill\n---\nfixture\n"),
                ),
            ] {
                assert!(
                    std::fs::File::create_new(path)
                        .and_then(|mut f| f.write_all(body.as_bytes()))
                        .is_ok(),
                    "prompt marker"
                );
            }
        }
    }

    fn check_prompt(parts: &[String]) {
        let prompt = parts.join("\n");
        assert!(
            prompt.contains("Git repository: no")
                && prompt.contains("lab-inner-rule")
                && prompt.contains("lab-inner-skill")
                && !prompt.contains("lab-outer-rule")
                && !prompt.contains("lab-outer-skill"),
            "prompt boundary"
        );
    }

    async fn close_generation(hub: Arc<Hub>, mut watch: w3_db::Watch) {
        for s in hub.sessions() {
            assert!(crate::engine::wait_idle(&s, WAIT).await);
            check_lab_route(&hub, &s.lock());
        }
        hub.shutdown.cancel();
        let reply = hub.store.w3_queue_close().expect("close");
        drop(hub);
        assert!(
            tokio::task::spawn_blocking(move || {
                let d = std::time::Instant::now() + WAIT;
                matches!(w3_db::receive_before(&reply, d), Ok(Ok(()))) && watch.wait_until(d)
            })
            .await
            .ok()
                == Some(true)
        );
    }

    fn text(id: &str) -> Message {
        let mut m = user_message(MessageSource::Human, "prompt".into(), vec![]);
        m.id = id.into();
        m
    }

    fn history_tail(tail: &[Message]) -> Vec<Message> {
        let mut rows = vec![text("old"), text("summary")];
        rows[1].source = MessageSource::Compaction;
        rows.extend_from_slice(tail);
        rows
    }

    fn entry(s: &Session, queue: Vec<Message>) -> SuspendedSession {
        SuspendedSession {
            id: s.id.clone(),
            queue,
            kind: ResumeKind::None,
        }
    }

    async fn seed(hub: &Arc<Hub>, rows: &[Message]) -> Arc<Session> {
        let s = crate::ops::tests::new_live(hub).await;
        {
            let mut st = s.lock();
            check_lab_route(hub, &st);
            st.info.title = "fixed".into();
            st.messages = rows.to_vec();
        }
        crate::ops::persist(hub, &s);
        assert!(hub.store.flush().is_ok() && !s.lock().text_base.conflicted());
        snapshot(hub, &s.id, rows, false);
        s
    }

    // Verify the parent and every physical column on an independent connection.
    fn snapshot(hub: &Hub, sid: &str, rows: &[Message], bad_first: bool) {
        snapshot_at(&hub.store.path, &hub.opts.data_dir, sid, rows, bad_first);
    }

    fn snapshot_at(path: &Path, data: &Path, sid: &str, rows: &[Message], bad_first: bool) {
        let db =
            rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap_or_else(|_| panic!("reader"));
        let tx = db
            .unchecked_transaction()
            .unwrap_or_else(|_| panic!("snapshot"));
        let (info, cwd): (String, String) = tx
            .query_row(
                "SELECT info,cwd FROM sessions WHERE id=?1 AND closed_at IS NULL",
                [sid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or_else(|_| panic!("parent"));
        assert!(
            Path::new(&cwd).as_os_str() == data.as_os_str()
                && serde_json::from_str::<SessionInfo>(&info)
                    .is_ok_and(|i| i.id == sid && i.title == "fixed" && i.cwd == cwd),
            "parent route"
        );
        let mut stmt = tx.prepare("SELECT seq,id,time,data,layout_meta FROM messages WHERE session_id=?1 ORDER BY seq")
            .unwrap_or_else(|_| panic!("rows"));
        let mut actual = stmt.query([sid]).unwrap_or_else(|_| panic!("query"));
        for (i, m) in rows.iter().enumerate() {
            let row = actual.next().ok().flatten().expect("missing row");
            assert!(
                row.get::<_, u64>(0).ok() == Some(i as u64)
                    && row.get::<_, String>(1).is_ok_and(|v| v == m.id)
                    && row.get::<_, i64>(2).ok() == Some(m.time)
            );
            let data: String = row.get(3).unwrap_or_else(|_| panic!("body"));
            let layout: String = row.get(4).unwrap_or_else(|_| panic!("layout"));
            assert!(
                serde_json::from_str::<ref_proto::MessageLayoutMeta>(&layout).ok()
                    == Some(ref_proto::compute_layout_meta(i as u64, m))
            );
            if bad_first && i == 0 {
                assert!(data == "{");
            } else {
                assert!(serde_json::from_str::<serde_json::Value>(&data).ok() == Some(json!(m)));
            }
        }
        assert!(matches!(actual.next(), Ok(None)));
        drop(actual);
        drop(stmt);
        assert!(tx.commit().is_ok() && db.close().is_ok());
    }

    fn rewrite(hub: &Hub, sid: &str, rows: &[Message], reverse: bool, bad_first: bool) {
        let db = rusqlite::Connection::open_with_flags(
            &hub.store.path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .unwrap_or_else(|_| panic!("independent writer"));
        let tx = db
            .unchecked_transaction()
            .unwrap_or_else(|_| panic!("write"));
        assert!(
            tx.execute("DELETE FROM messages WHERE session_id=?1", [sid])
                .is_ok_and(|n| n > 0),
            "remove rows"
        );
        for n in 0..rows.len() {
            let i = if reverse { rows.len() - 1 - n } else { n };
            let m = &rows[i];
            let data = if bad_first && i == 0 {
                "{".into()
            } else {
                serde_json::to_string(m).unwrap_or_else(|_| panic!("body"))
            };
            let layout = ref_proto::compute_layout_meta(i as u64, m);
            assert!(matches!(tx.execute("INSERT INTO messages(session_id,seq,id,time,data,layout_meta) VALUES(?,?,?,?,?,?)",
                rusqlite::params![sid, i as u64, m.id, m.time, data, json!(layout).to_string()]), Ok(1)), "write row");
        }
        assert!(tx.commit().is_ok() && db.close().is_ok());
        snapshot(hub, sid, rows, bad_first);
    }

    fn resident(hub: &Hub, sid: &str, rows: &[Message], w: usize) -> Arc<Session> {
        assert!(hub.store.flush().is_ok());
        snapshot(hub, sid, rows, false);
        let s = hub.session(sid).expect("winner");
        {
            let st = s.lock();
            check_lab_route(hub, &st);
            assert!(st.window_start_seq == w as u64 && st.info.id == sid && !st.closed);
            assert!(st.run.is_none() && st.queue.is_empty() && st.handoff_queue.is_none());
            assert!(!st.text_base.conflicted() && st.last_run_id.is_none());
            assert!(json!(st.messages) == json!(&rows[w..]));
        }
        s
    }

    fn observer(hub: &Arc<Hub>) -> Arc<crate::hub::Conn> {
        let c = hub.add_conn();
        c.lock().hello = true;
        c.lock().watch_all = true;
        check_observer(hub, &c);
        c
    }

    fn check_observer(hub: &Hub, c: &crate::hub::Conn) {
        assert!(
            hub.conns().iter().any(|v| std::ptr::eq(v.as_ref(), c)),
            "observer missing"
        );
        let st = c.lock();
        assert!(
            st.hello
                && st.watch_all
                && !c.kill.is_cancelled()
                && !c.out.overflow.load(Ordering::SeqCst),
            "incomplete observer"
        );
    }

    fn hits(hub: &Hub, step: Step) -> usize {
        lock(&hub.update.claim_step.3)
            .iter()
            .filter(|t| matches!(t, PrefixTrace::At(s) if *s == step))
            .count()
    }

    fn batches(hub: &Hub, expected: &[(&str, u64, &[&str], bool)]) {
        let log = lock(&hub.update.claim_step.3);
        let mut iter = log.iter().filter(|t| !matches!(t, PrefixTrace::At(_)));
        for &(id, w, keys, ok) in expected {
            assert!(
                matches!(iter.next(), Some(PrefixTrace::Lookup { sid, window, ids, batch: true })
                if sid == id && *window == w && ids.iter().map(String::as_str).eq(keys.iter().copied()))
            );
            assert!(matches!(iter.next(), Some(PrefixTrace::Returned(result)) if *result == ok));
        }
        assert!(iter.next().is_none());
    }

    fn expect_trace(hub: &Hub, want: &[PrefixTrace]) {
        use PrefixTrace::*;
        let log = lock(&hub.update.claim_step.3);
        assert_eq!(log.len(), want.len(), "prefix trace length");
        for (i, (got, expected)) in log.iter().zip(want).enumerate() {
            assert!(
                match (got, expected) {
                    (At(a), At(b)) => a == b,
                    (
                        Lookup {
                            sid,
                            window,
                            ids,
                            batch: true,
                        },
                        Lookup {
                            sid: s,
                            window: w,
                            ids: k,
                            batch: true,
                        },
                    ) => sid == s && window == w && ids == k,
                    (Returned(a), Returned(b)) => a == b,
                    (JoinFailed, JoinFailed) => true,
                    _ => false,
                },
                "prefix event {i}"
            );
        }
    }

    // Build the expected sequence from fixture inputs, never from recorded events.
    fn prefixes(expected: &[(&str, u64, &[&str], bool)]) -> Vec<PrefixTrace> {
        use PrefixTrace::*;
        let mut trace = Vec::new();
        for &(sid, window, keys, ok) in expected {
            trace.push(At(Step::WindowTaken));
            if window != 0 && !keys.is_empty() {
                trace.push(At(Step::PrefixWorker));
            }
            trace.push(Lookup {
                sid: sid.into(),
                window,
                ids: keys.iter().map(|k| k.to_string()).collect(),
                batch: true,
            });
            trace.push(Returned(ok));
            if ok {
                trace.push(At(Step::PrefixReturned));
            }
        }
        trace
    }

    fn dispatched(mut trace: Vec<PrefixTrace>, members: usize, pinned: bool) -> Vec<PrefixTrace> {
        use PrefixTrace::At;
        trace.push(At(Step::MembersReady));
        for i in 0..members {
            trace.push(At(Step::BeforeInstall(i)));
            trace.push(At(Step::Installed(i)));
        }
        for i in 0..members {
            trace.push(At(Step::BeforeDispatch(i)));
        }
        trace.push(At(Step::Retiring));
        if pinned {
            trace.push(At(Step::Immediate));
        }
        trace
    }

    struct Draft {
        session: Arc<Session>,
        base: Arc<crate::store::TextBase>,
        window: u64,
        last: Option<u64>,
        force: bool,
        conflict: bool,
        closed: bool,
        messages: Vec<Message>,
        queue: Vec<Message>,
        shadow: Option<Arc<[Message]>>,
        shadow_copy: Option<Vec<Message>>,
    }

    fn freeze(hub: &Hub, s: &Arc<Session>) -> Draft {
        let st = s.lock();
        check_lab_route(hub, &st);
        assert!(st.info.id == s.id && st.run.is_none(), "draft owner");
        Draft {
            session: s.clone(),
            base: st.text_base.clone(),
            window: st.window_start_seq,
            last: st.last_run_id,
            force: st.force_persist,
            conflict: st.text_base.conflicted(),
            closed: st.closed,
            messages: st.messages.clone(),
            queue: st.queue.iter().cloned().collect(),
            shadow: st.handoff_queue.clone(),
            shadow_copy: st.handoff_queue.as_deref().map(<[Message]>::to_vec),
        }
    }

    fn same_messages(a: &[Message], b: &[Message]) {
        assert_eq!(a.len(), b.len(), "draft length");
        for (x, y) in a.iter().zip(b) {
            let left = serde_json::to_value(x).unwrap_or_else(|_| panic!("actual message"));
            let right = serde_json::to_value(y).unwrap_or_else(|_| panic!("expected message"));
            assert!(left == right, "draft content");
        }
    }

    fn unchanged(hub: &Hub, want: &Draft) {
        let st = want.session.lock();
        check_lab_route(hub, &st);
        assert!(
            st.info.id == want.session.id
                && st.run.is_none()
                && Arc::ptr_eq(&st.text_base, &want.base)
                && st.window_start_seq == want.window
                && st.last_run_id == want.last
                && st.force_persist == want.force
                && st.text_base.conflicted() == want.conflict
                && st.closed == want.closed,
            "draft state"
        );
        same_messages(&st.messages, &want.messages);
        same_messages(&st.queue.iter().cloned().collect::<Vec<_>>(), &want.queue);
        match (&st.handoff_queue, &want.shadow, &want.shadow_copy) {
            (None, None, None) => {}
            (Some(now), Some(original), Some(copy)) => {
                assert!(Arc::ptr_eq(now, original), "shadow identity");
                same_messages(now, copy);
            }
            _ => panic!("shadow presence"),
        }
    }

    enum Expected {
        Absent,
        Live(Draft),
        Replaced { original: Draft, current: Draft },
        FirstInstalled(Draft),
        Cold { window: u64, messages: Vec<Message> },
    }

    fn check_members(hub: &Hub, r: &UpdateResume, want: &[Expected]) -> usize {
        assert_eq!(want.len(), r.sessions.len(), "member evidence");
        let mut seen = HashSet::new();
        let mut installed = 0;
        let mut present = 0;
        for (i, (e, state)) in r.sessions.iter().zip(want).enumerate() {
            assert!(seen.insert(&e.id), "duplicate member");
            if matches!(state, Expected::Absent) {
                assert!(hub.session(&e.id).is_none(), "unexpected load");
                continue;
            }
            present += 1;
            let s = hub.session(&e.id).expect("missing member");
            assert!(s.id == e.id, "wrong member");
            let draft = match state {
                Expected::Absent => unreachable!(),
                Expected::Live(draft) => draft,
                Expected::FirstInstalled(draft) => {
                    assert!(
                        i == 0
                            && want.len() == 2
                            && matches!(&want[1], Expected::Live(_) | Expected::Replaced { .. }),
                        "partial installation"
                    );
                    installed = 1;
                    same_messages(&draft.queue, &e.queue);
                    draft
                }
                Expected::Replaced { original, current } => {
                    assert!(
                        original.session.id == e.id && !Arc::ptr_eq(&s, &original.session),
                        "replacement"
                    );
                    unchanged(hub, original);
                    current
                }
                Expected::Cold { window, messages } => {
                    let st = s.lock();
                    check_lab_route(hub, &st);
                    assert!(
                        st.info.id == e.id
                            && st.window_start_seq == *window
                            && !st.closed
                            && !st.force_persist
                            && st.run.is_none()
                            && st.last_run_id.is_none()
                            && !st.text_base.conflicted()
                            && st.queue.is_empty()
                            && st.handoff_queue.is_none(),
                        "cold winner"
                    );
                    same_messages(&st.messages, messages);
                    continue;
                }
            };
            assert!(Arc::ptr_eq(&s, &draft.session), "winner changed");
            assert!(
                draft.last.is_none_or(|id| id == 99)
                    && (i < installed || draft.queue.iter().all(|m| m.id == "arrival")),
                "unexpected delivery"
            );
            unchanged(hub, draft);
        }
        assert_eq!(hub.sessions().len(), present, "member table");
        installed
    }

    // The async stack only signals and waits. A separate worker takes the
    // original lock and performs the intervention. Drop releases on unwind.
    async fn during<T: Send + 'static>(
        hub: &Arc<Hub>,
        step: Step,
        change: impl FnOnce(&Arc<Hub>) -> T + Send + 'static,
    ) -> T {
        let (signal, seen) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let (ack, done) = std::sync::mpsc::channel();
        hub.update.claim_step.arm(step, move || {
            let _ = signal.send(());
            let _ = ack.send(wait.recv_timeout(WAIT).is_ok());
            Ok(())
        });
        let h = hub.clone();
        let control = tokio::task::spawn_blocking(move || {
            assert!(seen.recv_timeout(WAIT).is_ok());
            let owner = {
                let rec = lock(&h.update.recovery);
                let rec = rec.as_ref().expect("gate owner");
                assert!(rec.issued.load(Ordering::Acquire), "unissued gate");
                Arc::downgrade(rec)
            };
            let evidence = change(&h);
            assert!(release.send(()).is_ok() && done.recv_timeout(WAIT).ok() == Some(true));
            (owner, evidence)
        });
        tokio::time::timeout(WAIT, restore_after_update(hub))
            .await
            .unwrap_or_else(|_| panic!("restore timeout"));
        let (owner, evidence) = tokio::time::timeout(WAIT, control)
            .await
            .unwrap_or_else(|_| panic!("control timeout"))
            .unwrap_or_else(|_| panic!("control"));
        if let Some(rec) = lock(&hub.update.recovery).as_ref() {
            assert!(owner.ptr_eq(&Arc::downgrade(rec)), "changed recovery");
        }
        assert!(hits(hub, step) > 0 && lock(&hub.update.claim_step.0).is_none());
        evidence
    }

    fn material(hub: &Hub, r: &UpdateResume, result: Option<&UpdateResultFile>) -> Arc<Recovery> {
        let rec = lock(&hub.update.recovery).clone().expect("retained");
        assert!(rec.issued.load(Ordering::Acquire));
        {
            let incoming = lock(&rec.incoming);
            let Some(Incoming::Portable {
                resume: Some(body),
                feedback,
            }) = incoming.as_ref()
            else {
                panic!("missing original")
            };
            assert!(
                json!(body.as_ref()) == json!(r) && json!(feedback.as_deref()) == json!(result)
            );
        }
        rec
    }

    async fn refused(
        hub: &Arc<Hub>,
        c: &crate::hub::Conn,
        r: &UpdateResume,
        result: Option<&UpdateResultFile>,
        want: &[Expected],
    ) {
        let installed = check_members(hub, r, want);
        let winners = hub.sessions();
        check_observer(hub, c);
        let rec = material(hub, r, result);
        let status = hub.update.status_for(true);
        assert!(hub.update.quarantined.load(Ordering::Acquire) && !hub.update.last_open_allowed());
        assert!(status.phase == UpdatePhase::Error && status.just_updated_from.is_none());
        assert!(lock(&hub.update.state).error.as_deref() == Some(SLOT_ERROR));
        assert!(hits(hub, Step::Retiring) == 0 && hits(hub, Step::Immediate) == 0);
        for i in 0..r.sessions.len() {
            assert!(hits(hub, Step::Installed(i)) == usize::from(i < installed));
            assert!(hits(hub, Step::BeforeDispatch(i)) == 0);
        }
        let dir = hub.opts.state_dir.as_deref().expect("state");
        assert!(
            !dir.join(RESUME_FILE)
                .try_exists()
                .unwrap_or_else(|_| panic!("slot"))
        );
        let trace = lock(&hub.update.claim_step.3).len();
        let issued = calls(hub, IoPoint::BeforeCall);
        let expected: &[SlotOp] = if result.is_some() {
            &[SlotOp::Rename, SlotOp::Feedback, SlotOp::Claimed]
        } else {
            &[SlotOp::Rename, SlotOp::Claimed]
        };
        assert!(
            issued.as_slice() == expected && calls(hub, IoPoint::ReturnedOk).as_slice() == expected,
            "claim operations"
        );
        restore_after_update(hub).await;
        assert!(
            Arc::ptr_eq(&rec, &material(hub, r, result))
                && lock(&hub.update.claim_step.3).len() == trace
        );
        let old = json!({"sessions":[{"id":r.sessions[0].id}]});
        publish_raw(dir, "last-open.json", &old);
        let parent = attachments::state_dir(dir).unwrap_or_else(|_| panic!("last-open root"));
        let original = object(&parent, "last-open.json")
            .ok()
            .flatten()
            .expect("last-open");
        crate::last_open::start(hub).await;
        hub.last_open
            .send_with_offer(|offer| assert!(offer.is_none()));
        assert!(
            std::fs::read(dir.join("last-open.json")).is_ok_and(|b| serde_json::from_slice::<
                serde_json::Value,
            >(&b)
            .ok()
                == Some(old))
        );
        assert!(
            object(&parent, "last-open.json").ok().flatten() == Some(original),
            "last-open changed"
        );
        assert!(
            Arc::ptr_eq(&rec, &material(hub, r, result))
                && lock(&hub.update.claim_step.3).len() == trace
                && calls(hub, IoPoint::BeforeCall) == issued,
            "replay"
        );
        assert_eq!(check_members(hub, r, want), installed);
        assert!(
            winners
                .iter()
                .all(|s| hub.session(&s.id).is_some_and(|v| Arc::ptr_eq(s, &v))),
            "reloaded winner"
        );
        no_dispatch(hub, c, r, installed);
    }

    fn no_dispatch(hub: &Hub, c: &crate::hub::Conn, r: &UpdateResume, installed: usize) {
        check_observer(hub, c);
        let mut queues = 0;
        for frame in c.out.drain() {
            match frame {
                ServerFrame::Event {
                    session_id,
                    event: SessionEvent::Queue { messages },
                } => {
                    assert!(queues < installed && session_id == r.sessions[queues].id);
                    assert!(json!(messages) == json!(r.sessions[queues].queue));
                    queues += 1;
                }
                ServerFrame::Event {
                    event: SessionEvent::Part { .. } | SessionEvent::Message { .. },
                    ..
                } => panic!("unexpected dispatch"),
                _ => {}
            }
        }
        assert_eq!(queues, installed);
        check_observer(hub, c);
    }

    async fn delivered(hub: &Arc<Hub>, r: &UpdateResume, result: Option<&UpdateResultFile>) {
        assert!(
            lock(&hub.update.recovery).is_none() && !hub.update.quarantined.load(Ordering::Acquire)
        );
        let status = hub.update.status_for(true);
        if let Some(f) = result {
            assert!(
                status.phase == UpdatePhase::Error
                    && status.just_updated_from.is_none()
                    && lock(&hub.update.state).error.as_ref() == Some(&f.error),
                "delivered feedback"
            );
        } else {
            assert!(status.just_updated_from.as_deref() == Some(r.updated_from.as_str()));
        }
        for (i, e) in r.sessions.iter().enumerate() {
            assert!(hits(hub, Step::Installed(i)) == 1 && hits(hub, Step::BeforeDispatch(i)) == 1);
            let s = hub.session(&e.id).expect("delivered");
            assert!(crate::engine::wait_idle(&s, WAIT).await && hub.store.flush().is_ok());
            let st = s.lock();
            check_lab_route(hub, &st);
            assert!(!st.text_base.conflicted() && st.queue.is_empty());
            assert!(st.last_run_id.is_some() != e.queue.is_empty());
            if !e.queue.is_empty() {
                assert!(
                    st.messages
                        .last()
                        .is_some_and(|m| m.role == Role::Assistant && m.raw_text() == "done")
                );
                for q in &e.queue {
                    assert!(st.messages.iter().filter(|m| m.id == q.id).count() == 1);
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queue_prefix_collision_refuses_delivery() {
        for mode in ["shared", "degraded", "text"] {
            for reverse in [false, true] {
                let lab = Lab::new().await;
                let (old, watch) = lab.open("shared");
                let q = text("q");
                let mut rows = history_tail(std::slice::from_ref(&q));
                let s = seed(&old, &rows).await;
                rows[0].id = q.id.clone();
                rewrite(&old, &s.id, &rows, reverse, false);
                close_generation(old, watch).await;
                let (hub, watch) = lab.open(mode);
                let live = crate::ops::get_or_load(&hub, &s.id)
                    .await
                    .unwrap_or_else(|_| panic!("cold"));
                let winner = resident(&hub, &s.id, &rows, 3);
                assert!(Arc::ptr_eq(&winner, &live));
                let original = freeze(&hub, &live);
                let alias = live.lock().dup_anchor.as_ref().expect("anchor").id.clone();
                assert!(alias != q.id && !crate::store::valid_id(&alias));
                let mut queued = q.clone();
                queued.id = alias.clone();
                assert!(load_suspended(&hub, entry(&s, vec![queued])).await.is_err());
                batches(&hub, &[(&s.id, 3, &[&alias], false)]);
                unchanged(&hub, &original);
                rows[0].id = "old".into();
                rewrite(&hub, &s.id, &rows, reverse, false);
                assert!(
                    load_suspended(&hub, entry(&s, vec![q.clone()]))
                        .await
                        .is_err()
                );
                batches(
                    &hub,
                    &[(&s.id, 3, &[&alias], false), (&s.id, 3, &["q"], false)],
                );
                unchanged(&hub, &original);
                // Even deleting both physical hits cannot erase the winner's frozen history.
                rows[2].id = "other".into();
                rewrite(&hub, &s.id, &rows, reverse, false);
                assert!(live.lock().text_base.ambiguous(&q.id));
                assert!(load_suspended(&hub, entry(&s, vec![q])).await.is_err());
                assert!(hits(&hub, Step::PrefixReturned) == 1 && live.lock().queue.is_empty());
                expect_trace(
                    &hub,
                    &prefixes(&[
                        (&s.id, 3, &[&alias], false),
                        (&s.id, 3, &["q"], false),
                        (&s.id, 3, &["q"], true),
                    ]),
                );
                unchanged(&hub, &original);
                close_generation(hub, watch).await;
                lab.finish(0).await;
            }
            for (landed, reverse, bad) in [
                (true, false, false),
                (true, true, false),
                (true, true, true),
                (false, false, false),
                (false, false, true),
            ] {
                for hit in [None, Some("a"), Some("b"), Some("z")] {
                    let lab = Lab::new().await;
                    let probe = mode == "shared" && landed && !reverse && !bad && hit.is_none();
                    if probe {
                        sentinels(&lab);
                    }
                    let (old, watch) = lab.open("shared");
                    let queue = vec![text("a"), text("b"), text("z")];
                    let mut rows = history_tail(if landed { &queue } else { &[] });
                    let s = seed(&old, &rows).await;
                    if probe {
                        let (cfg, info) = {
                            let st = s.lock();
                            check_lab_route(&old, &st);
                            assert!(st.system.is_none());
                            (st.cfg.clone(), st.info.clone())
                        };
                        check_prompt(&crate::prompt::build(&crate::prompt::PromptInput {
                            cfg: &cfg,
                            agent: &info.agent,
                            cwd: Path::new(&info.cwd),
                            home: None,
                            mcp_instructions: vec![],
                        }));
                    }
                    let mut r = pair(ref_proto::now_ms()).0;
                    r.sessions.push(entry(&s, queue));
                    assert!(write_resume(&lab.dir, &r).is_ok());
                    close_generation(old, watch).await;
                    let (hub, watch) = lab.open(mode);
                    let c = observer(&hub);
                    let expected = r.clone();
                    let sid = s.id.clone();
                    let want = during(&hub, Step::WindowTaken, move |h| {
                        material(h, &expected, None);
                        let live = resident(h, &sid, &rows, 1);
                        let base = live.lock().text_base.clone();
                        if let Some(id) = hit {
                            rows[0].id = id.into();
                            rewrite(h, &sid, &rows, reverse, bad);
                        }
                        assert!(Arc::ptr_eq(&base, &live.lock().text_base));
                        let draft = freeze(h, &live);
                        same_messages(&draft.messages, &rows[1..]);
                        [Expected::Live(draft)]
                    })
                    .await;
                    let checks: &[(&str, u64, &[&str], bool)] =
                        &[(&s.id, 1, &["a", "b", "z"], hit.is_none())];
                    batches(&hub, checks);
                    if hit.is_some() {
                        assert!(hits(&hub, Step::BeforeInstall(0)) == 0);
                        expect_trace(&hub, &prefixes(checks));
                        refused(&hub, &c, &r, None, &want).await;
                    } else {
                        expect_trace(&hub, &dispatched(prefixes(checks), 1, false));
                        delivered(&hub, &r, None).await;
                    }
                    if probe {
                        let live = hub.session(&s.id).expect("cold winner");
                        check_prompt(live.lock().system.as_deref().expect("cold system"));
                    }
                    close_generation(hub, watch).await;
                    if hit.is_some() {
                        lab.finish(0).await;
                    } else {
                        lab.expect_members(&[&s.id]).await;
                    }
                }
            }
        }
    }

    fn pending(sid: &str) -> PendingUpdateTool {
        PendingUpdateTool {
            session_id: sid.into(),
            message_id: "p".into(),
            call_id: "tool".into(),
            part_index: 0,
            from_version: "1".into(),
            to_version: ref_proto::APP_VERSION.into(),
        }
    }

    fn running() -> Message {
        let mut m = crate::session::new_message(
            Role::Assistant,
            MessageSource::Human,
            vec![Part::Tool {
                call_id: "tool".into(),
                name: "ref_update".into(),
                purpose: "update".into(),
                input: json!({"action":"apply"}),
                raw_input: r#"{"action":"apply"}"#.into(),
                state: ToolState::Running,
                output: None,
                meta: None,
                images: vec![],
                time: 1,
                time_end: None,
                run_at: None,
                provider_data: None,
            }],
        );
        m.id = "p".into();
        m.time_end = Some(m.time);
        m
    }

    #[derive(Debug)]
    struct PtEvidence {
        cancelled_before: bool,
        early_pair: bool,
        caller_conflict: bool,
        disk_cancelled: bool,
        disk_matches_part: bool,
    }

    // Drain disjoint intervals. Empty Queue notifications, streaming Parts
    // and whole-message replays cannot witness an installation or settlement.
    fn pt_events(
        hub: &Hub,
        c: &crate::hub::Conn,
        r: &UpdateResume,
        installing: bool,
    ) -> Option<Part> {
        check_observer(hub, c);
        let mut expected = r
            .sessions
            .iter()
            .filter(|s| installing && !s.queue.is_empty());
        let mut terminal = None;
        for frame in c.out.drain() {
            let ServerFrame::Event { session_id, event } = frame else {
                continue;
            };
            match event {
                SessionEvent::Queue { messages } if !messages.is_empty() => {
                    let next = expected.next().expect("extra installation");
                    assert!(session_id == next.id, "installation order");
                    same_messages(&messages, &next.queue);
                }
                SessionEvent::Part {
                    message_id,
                    index,
                    part,
                } if message_id == "p"
                    || matches!(&part, Part::Tool { call_id, .. } if call_id == "tool") =>
                {
                    assert!(
                        session_id == r.sessions[0].id
                            && message_id == "p"
                            && index == 0
                            && matches!(&part, Part::Tool { call_id, .. } if call_id == "tool"),
                        "wrong slot"
                    );
                    assert!(terminal.replace(part).is_none(), "duplicate settlement");
                }
                _ => {}
            }
        }
        assert!(expected.next().is_none(), "missing installation");
        check_observer(hub, c);
        terminal
    }

    // Only the clock value comes from the observation. Preserve the sealed
    // assistant, tool identity, input, start, absent metadata and cleared run_at.
    fn pt_message(original: &Message, observed: &Part, want: ToolState, text: String) -> Message {
        let Part::Tool {
            time_end: Some(end),
            ..
        } = observed
        else {
            panic!("missing tool end")
        };
        assert!(
            *end >= original.time && *end <= ref_proto::now_ms(),
            "tool clock"
        );
        let mut m = original.clone();
        let [
            Part::Tool {
                state,
                output,
                time_end,
                ..
            },
        ] = &mut m.parts[..]
        else {
            panic!("fixture slot")
        };
        *state = want;
        *output = Some(text);
        *time_end = Some(*end);
        assert!(json!(observed) == json!(m.parts[0]), "tool result");
        m
    }

    fn pt_run(
        hub: &Hub,
        draft: &Draft,
        history: &[Message],
        conflict: bool,
        finished: bool,
    ) -> (u64, Message) {
        let s = &draft.session;
        assert!(
            hub.session(&s.id).is_some_and(|v| Arc::ptr_eq(&v, s)),
            "winner changed"
        );
        let st = s.lock();
        check_lab_route(hub, &st);
        let run = st.last_run_id.expect("missing run");
        assert!(
            st.info.id == s.id
                && !st.closed
                && Arc::ptr_eq(&st.text_base, &draft.base)
                && st.text_base.conflicted() == conflict
                && st.window_start_seq == 1
                && st.queue.is_empty()
                && st.handoff_queue.is_none()
                && st.run.as_ref().is_none_or(|r| r.id == run)
        );
        let (tail, prefix) = st.messages.split_last().expect("model tail");
        same_messages(prefix, &history[1..]);
        assert!(
            tail.role == Role::Assistant
                && tail.agent.as_deref() == Some("build")
                && tail.model.as_ref() == Some(&st.info.model)
                && tail.error.is_none()
                && !history.iter().any(|m| m.id == tail.id)
        );
        if finished {
            assert!(
                st.run.is_none()
                    && st.info.status == SessionStatus::Idle
                    && st.info.last_error.is_none()
                    && tail.time_end.is_some()
                    && tail.usage.is_some()
                    && matches!(&tail.parts[..], [Part::Text { text, .. }] if text == "done"),
                "model completion"
            );
        }
        (run, tail.clone())
    }

    use crate::store::final_probe::{self, Gate, Point as DbPoint};
    use std::time::{Duration, Instant};

    struct PtGates {
        live: Gate,
        staged: Gate,
        committed: Gate,
        cleaned: Gate,
        checked: [Gate; 4],
        answered: [Gate; 2],
    }

    impl PtGates {
        fn arm(path: &Path, a: &str, b: &str) -> Self {
            use DbPoint::*;
            let arm = |sid, p| final_probe::arm(path, sid, p);
            Self {
                live: arm(a, LiveStart),
                staged: arm(a, Staged),
                committed: arm(a, Committed),
                cleaned: arm(a, AfterCleanup),
                checked: [
                    arm(a, CheckedQueued),
                    arm(a, CheckedStart),
                    arm(b, CheckedQueued),
                    arm(b, CheckedStart),
                ],
                answered: [arm(a, Answered), arm(b, Answered)],
            }
        }

        fn held(&self, peer: &Gate) {
            assert!(
                peer.reached(Duration::ZERO) && peer.count() == 1,
                "peer save gate"
            );
            assert_eq!(self.live.count(), 0, "unchecked caller save");
            for gate in [&self.staged, &self.committed, &self.cleaned] {
                assert_eq!(gate.count(), 1, "caller save before peer");
            }
            assert!(
                self.checked.iter().all(|g| g.count() == 1),
                "missing or duplicate checked save"
            );
            assert_eq!(self.answered.each_ref().map(Gate::count), [1, 0]);
        }
    }

    async fn pt_close(hub: Arc<Hub>, watch: w3_db::Watch, exits: [Gate; 2]) {
        close_generation(hub, watch).await;
        let deadline = Instant::now() + WAIT;
        for exit in exits {
            assert!(exit.seen_before(1, deadline).await, "conflict watcher");
        }
    }

    async fn pt_receipt_case(mode: &str, queued: bool, feedback: bool) -> PtEvidence {
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let lab = Lab::with_pt_probe(Some(tx)).await;
        let (old, watch) = lab.open("shared");
        let original = history_tail(&[running()]);
        let other = history_tail(&[]);
        let caller = seed(&old, &original).await;
        let peer = seed(&old, &other).await;
        let (a, b) = (caller.id.clone(), peer.id.clone());
        assert!(a != b);
        let exits = |hub: &Hub| {
            [&a, &b].map(|id| final_probe::arm(&hub.store.path, id, DbPoint::WatchExit))
        };
        let prompt = |id: &str, body: &str| {
            let mut m = user_message(MessageSource::Human, body.into(), vec![]);
            m.id = id.into();
            m
        };
        let (mut r, f) = pair(ref_proto::now_ms());
        let q = if queued {
            vec![prompt("u", "caller-u")]
        } else {
            vec![]
        };
        r.sessions = vec![entry(&caller, q), entry(&peer, vec![prompt("w", "peer-w")])];
        r.pending_update_tool = Some(pending(&a));
        // Ordinary inbound samples, not evidence of the old apply's authority.
        assert!(write_resume(&lab.dir, &r).is_ok());
        let result = feedback.then_some(f);
        if let Some(f) = &result {
            assert!(write_result(&lab.dir, f).is_ok());
        }
        drop((caller, peer));
        let old_exits = exits(&old);
        pt_close(old, watch, old_exits).await;

        let (hub, watch) = lab.open(mode);
        assert!(hub.sessions().is_empty());
        snapshot(&hub, &a, &original, false);
        snapshot(&hub, &b, &other, false);
        let c = observer(&hub);
        let probe = crate::ops::tests::Probe::install(&hub, None);
        let exits = exits(&hub);
        let gates = PtGates::arm(&hub.store.path, &a, &b);
        // The peer has committed, but its receipt has not reached the restorer.
        let stop = final_probe::pause(&hub.store.path, &b, DbPoint::BeforeAnswer);
        let deadline = Instant::now() + Duration::from_secs(12);
        let restoring = hub.clone();
        let restore = tokio::spawn(async move { restore_after_update(&restoring).await });
        assert!(stop.seen_before(1, deadline).await, "peer answer");
        while hits(&hub, Step::Installed(1)) == 0 {
            assert!(Instant::now() < deadline, "installation timeout");
            tokio::task::yield_now().await;
        }
        gates.held(&stop);
        let mut before = original.clone();
        let mut delivered = other.clone();
        let (da, db, rec) = {
            let h = &hub;
            let expected = &r;
            let rec = material(h, expected, result.as_ref());
            let ops: &[SlotOp] = if feedback {
                &[SlotOp::Rename, SlotOp::Feedback, SlotOp::Claimed]
            } else {
                &[SlotOp::Rename, SlotOp::Claimed]
            };
            assert!(calls(h, IoPoint::BeforeCall) == ops && calls(h, IoPoint::ReturnedOk) == ops);
            assert!(
                probe.initializations() == [2, 2, 2, 2, 0]
                    && probe.count(crate::ops::tests::Point::OtherWinner) == 0
                    && h.sessions().len() == 2
            );
            let winner = |entry: &SuspendedSession| {
                let s = h.session(&entry.id).expect("missing winner");
                let d = freeze(h, &s);
                assert!(
                    s.id == entry.id
                        && d.window == 1
                        && d.last.is_none()
                        && !d.closed
                        && !d.conflict
                        && d.shadow.is_none()
                        && d.force != entry.queue.is_empty()
                );
                same_messages(&d.queue, &entry.queue);
                d
            };
            let da = winner(&expected.sessions[0]);
            let db = winner(&expected.sessions[1]);
            assert!(!Arc::ptr_eq(&da.base, &db.base));
            let state = if feedback {
                ToolState::Error
            } else {
                ToolState::Done
            };
            before[2] = pt_message(
                &original[2],
                &da.messages[1].parts[0],
                state,
                pt_output(feedback),
            );
            same_messages(&da.messages, &before[1..]);
            same_messages(&db.messages, &other[1..]);
            assert!(pt_events(h, &c, expected, true).is_none());
            assert_eq!(lab.accepted.load(Ordering::SeqCst), 0);
            before.extend_from_slice(&da.queue);
            delivered.extend_from_slice(&db.queue);
            snapshot(h, &da.session.id, &before, false);
            snapshot(h, &db.session.id, &delivered, false);
            assert!(Instant::now() < deadline);
            (da, db, Arc::downgrade(&rec))
        };
        let cancelled_before = matches!(
            before[2].parts[0],
            Part::Tool {
                state: ToolState::Cancelled,
                ..
            }
        );
        let reader = hub.clone();
        let rows = [(a.clone(), before.clone()), (b.clone(), delivered.clone())];
        tokio::task::spawn_blocking(move || {
            for (sid, rows) in rows {
                snapshot(&reader, &sid, &rows, false);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("held snapshot"));
        gates.held(&stop);
        let early_pair =
            hits(&hub, Step::BeforeDispatch(0)) != 0 || hits(&hub, Step::BeforeDispatch(1)) != 0;
        assert!(!restore.is_finished() && !early_pair && hits(&hub, Step::Retiring) == 0);
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        stop.release();
        assert!(matches!(
            timeout_at(deadline.into(), restore).await,
            Ok(Ok(()))
        ));
        assert!(
            stop.reached(Duration::ZERO) && Instant::now() < deadline,
            "peer hold expired"
        );
        let mut settled = original;
        let dispatch = async {
            let keys: &[&str] = if queued { &["u", "p"] } else { &["p"] };
            expect_trace(
                &hub,
                &dispatched(
                    prefixes(&[(&a, 1, keys, true), (&b, 1, &["w"], true)]),
                    2,
                    false,
                ),
            );
            assert!(rec.upgrade().is_none() && lock(&hub.update.recovery).is_none());
            assert!(
                hub.update.last_open_allowed() && !hub.update.quarantined.load(Ordering::Acquire)
            );
            let status = hub.update.status_for(true);
            if feedback {
                assert!(
                    status.phase == UpdatePhase::Error
                        && status.just_updated_from.is_none()
                        && lock(&hub.update.state).error.as_deref() == Some("failed")
                );
            } else {
                assert!(
                    status.phase == UpdatePhase::Idle
                        && status.just_updated_from.as_deref() == Some("1")
                );
            }
            let mut seen = [false; 2];
            for _ in 0..2 {
                let (sid, wire) = rx.recv().await.expect("model probe closed");
                let i = if sid == a && wire == (PtWire::Caller { queued, feedback }) {
                    0
                } else if sid == b && wire == PtWire::Peer {
                    1
                } else {
                    panic!("unexpected model request")
                };
                assert!(!std::mem::replace(&mut seen[i], true), "duplicate request");
            }
            let part = pt_events(&hub, &c, &r, false).expect("missing tool settlement");
            let state = if feedback {
                ToolState::Error
            } else {
                ToolState::Done
            };
            settled[2] = pt_message(&settled[2], &part, state, pt_output(feedback));
            settled.extend_from_slice(&da.queue);
            let ra = pt_run(&hub, &da, &settled, false, false);
            let rb = pt_run(&hub, &db, &delivered, false, false);
            assert!(ra.0 != rb.0);
            assert_eq!(seen, [true, true]);
            same_messages(&settled, &before);
            (ra, rb)
        };
        let (ra, rb) = timeout_at(deadline.into(), dispatch)
            .await
            .expect("dispatch window lost");

        // Idle precedes finish_run's persist. In this isolated generation the
        // index and Draft are the only permanent Session owners. RunGuard and
        // run_task both retain it across the final enqueue.
        let end = Instant::now() + WAIT;
        for d in [&da, &db] {
            assert!(
                crate::engine::wait_idle(&d.session, end.saturating_duration_since(Instant::now()))
                    .await
            );
            while Arc::strong_count(&d.session) != 2 {
                assert!(Instant::now() < end, "run owner retained");
                tokio::task::yield_now().await;
            }
        }
        while gates.live.count() == 0 || gates.cleaned.count() <= 1 {
            assert!(Instant::now() < end, "missing later caller save");
            tokio::task::yield_now().await;
        }
        let store = hub.store.clone();
        let sid = a.clone();
        let fence = tokio::task::spawn_blocking(move || final_probe::fence(&store, &sid, end));
        assert!(
            matches!(timeout_at(end.into(), fence).await, Ok(Ok(Ok(true)))),
            "store drain"
        );
        assert!(stop.reached(Duration::ZERO) && gates.checked.iter().all(|g| g.count() == 1));
        assert_eq!(gates.answered.each_ref().map(Gate::count), [1, 1]);
        assert_eq!(gates.live.count() + 1, gates.cleaned.count());
        let caller_conflict = da.base.conflicted();
        assert!(
            !caller_conflict
                && gates.committed.count() > 1
                && gates.committed.count() == gates.cleaned.count()
                && gates.staged.count() == gates.committed.count()
        );
        let (run_a, tail_a) = pt_run(&hub, &da, &settled, caller_conflict, true);
        let (run_b, tail_b) = pt_run(&hub, &db, &delivered, false, true);
        assert!(run_a == ra.0 && run_b == rb.0 && tail_a.id == ra.1.id && tail_b.id == rb.1.id);
        assert!(pt_events(&hub, &c, &r, false).is_none());
        settled.push(tail_a);
        delivered.push(tail_b);
        let path = hub.store.path.clone();
        let data = hub.opts.data_dir.clone();
        // Classify the physical caller independently of the conflict flag.
        // Both full snapshots below must then agree with the entire history.
        let db_read = rusqlite::Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap_or_else(|_| panic!("terminal reader"));
        let raw: String = db_read
            .query_row(
                "SELECT data FROM messages WHERE session_id=?1 AND seq=2 AND id='p'",
                [&a],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| panic!("terminal row"));
        assert!(db_read.close().is_ok());
        let saved: serde_json::Value =
            serde_json::from_str(&raw).unwrap_or_else(|_| panic!("terminal data"));
        let disk_cancelled = saved["parts"][0]["state"] == json!(ToolState::Cancelled);
        let disk_matches_part = saved == json!(settled[2]);
        assert!(disk_cancelled != disk_matches_part && disk_cancelled == caller_conflict);
        let disk = if disk_cancelled { &before } else { &settled };
        snapshot(&hub, &a, disk, false);
        snapshot(&hub, &b, &delivered, false);
        drop((da, db, stop, gates, c));
        pt_close(hub, watch, exits).await;
        snapshot_at(&path, &data, &a, disk, false);
        snapshot_at(&path, &data, &b, &delivered, false);
        lab.expect_members(&[&a, &b]).await;
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
        PtEvidence {
            cancelled_before,
            early_pair,
            caller_conflict,
            disk_cancelled,
            disk_matches_part,
        }
    }

    // A missed dispatch or missing model request is not a passing control.
    async fn pt_matrix() -> Vec<(&'static str, bool, PtEvidence, PtEvidence)> {
        let mut cases = Vec::new();
        for mode in ["shared", "degraded", "text"] {
            for feedback in [false, true] {
                let queued = pt_receipt_case(mode, true, feedback).await;
                let control = pt_receipt_case(mode, false, feedback).await;
                cases.push((mode, feedback, queued, control));
            }
        }
        cases
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claimed_tool_must_not_persist_loader_cancellation() {
        let cases = pt_matrix().await;
        let safe = |e: &PtEvidence| {
            !e.cancelled_before && !e.caller_conflict && !e.disk_cancelled && e.disk_matches_part
        };
        assert!(
            cases
                .iter()
                .all(|(_, _, queued, control)| safe(control) && safe(queued)),
            "terminal durability (mode, feedback, queued, control): {cases:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claimed_tool_must_not_dispatch_without_receipts() {
        let cases = pt_matrix().await;
        assert!(
            cases
                .iter()
                .all(|(_, _, queued, control)| !queued.early_pair && !control.early_pair),
            "premature dispatch (mode, feedback, queued, control): {cases:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queue_and_pending_share_one_prefix_read() {
        for mode in ["shared", "degraded", "text"] {
            for with_queue in [false, true] {
                for feedback in [false, true] {
                    for hit in [None, Some("p"), Some("v")] {
                        if !with_queue && hit == Some("v") {
                            continue;
                        }
                        let lab = Lab::new().await;
                        let (old, watch) = lab.open("shared");
                        let mut rows = history_tail(&[running()]);
                        assert!(
                            rows.iter().filter(|m| m.id == "p").count() == 1
                                && matches!(
                                    &rows[2].parts[..],
                                    [Part::Tool {
                                        state: ToolState::Running,
                                        ..
                                    }]
                                )
                        );
                        let caller = seed(&old, &rows).await;
                        let mut other = history_tail(&[]);
                        other[0].id = "p".into();
                        let peer = seed(&old, &other).await;
                        let silent = seed(&old, &other).await;
                        let (mut r, f) = pair(ref_proto::now_ms());
                        let q = if with_queue {
                            vec![text("u"), text("v")]
                        } else {
                            vec![]
                        };
                        r.sessions = vec![
                            entry(&caller, q),
                            entry(&peer, vec![text("w")]),
                            entry(&silent, vec![]),
                        ];
                        r.pending_update_tool = Some(pending(&caller.id));
                        assert!(write_resume(&lab.dir, &r).is_ok());
                        let result = feedback.then_some(f);
                        if let Some(f) = &result {
                            assert!(write_result(&lab.dir, f).is_ok());
                        }
                        close_generation(old, watch).await;
                        let (hub, watch) = lab.open(mode);
                        let c = observer(&hub);
                        let sid = caller.id.clone();
                        let expected = (r.clone(), result.clone());
                        let want = during(&hub, Step::WindowTaken, move |h| {
                            material(h, &expected.0, expected.1.as_ref());
                            // Ordinary loader cancellation is not an update credential.
                            // Only use this control if Running is STILL on disk.
                            assert!(h.store.flush().is_ok());
                            snapshot(h, &sid, &rows, false);
                            let live = h.session(&sid).expect("caller");
                            {
                                let st = live.lock();
                                check_lab_route(h, &st);
                                assert!(
                                    st.window_start_seq == 1
                                        && st.messages.len() == 2
                                        && !st.text_base.conflicted()
                                );
                                assert!(
                                    st.info.id == sid
                                        && !st.closed
                                        && !st.force_persist
                                        && st.run.is_none()
                                        && st.last_run_id.is_none()
                                        && st.queue.is_empty()
                                        && st.handoff_queue.is_none()
                                );
                                same_messages(&st.messages[..1], &rows[1..2]);
                                assert!(pending_matches(&st, &pending(&sid), true));
                                assert!(matches!(
                                    &st.messages[1].parts[..],
                                    [Part::Tool {
                                        state: ToolState::Cancelled,
                                        ..
                                    }]
                                ));
                            }
                            if let Some(id) = hit {
                                rows[0].id = id.into();
                                rewrite(h, &sid, &rows, false, false);
                            }
                            [
                                Expected::Live(freeze(h, &live)),
                                Expected::Absent,
                                Expected::Absent,
                            ]
                        })
                        .await;
                        let keys: &[&str] = if with_queue { &["u", "v", "p"] } else { &["p"] };
                        if hit.is_some() {
                            batches(&hub, &[(&caller.id, 1, keys, false)]);
                            assert!(hits(&hub, Step::BeforeInstall(0)) == 0);
                            expect_trace(&hub, &prefixes(&[(&caller.id, 1, keys, false)]));
                            refused(&hub, &c, &r, result.as_ref(), &want).await;
                        } else {
                            let checks: &[(&str, u64, &[&str], bool)] = &[
                                (&caller.id, 1, keys, true),
                                (&peer.id, 1, &["w"], true),
                                (&silent.id, 1, &[], true),
                            ];
                            batches(&hub, checks);
                            expect_trace(&hub, &dispatched(prefixes(checks), 3, false));
                            for i in 0..3 {
                                assert!(
                                    hits(&hub, Step::Installed(i)) == 1
                                        && hits(&hub, Step::BeforeDispatch(i)) == 1
                                );
                            }
                            let live = hub.session(&silent.id).expect("silent");
                            let st = live.lock();
                            check_lab_route(&hub, &st);
                            assert!(st.run.is_none() && st.last_run_id.is_none());
                        }
                        close_generation(hub, watch).await;
                        if hit.is_some() {
                            lab.finish(0).await;
                        } else {
                            lab.expect_members(&[&caller.id, &peer.id]).await;
                        }
                    }
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn either_occupied_snapshot_refuses_the_whole_batch() {
        for id in ["b", "a"] {
            let lab = Lab::new().await;
            let (old, watch) = lab.open("shared");
            let mut rows = history_tail(&[]);
            rows[0].id = id.into();
            let s = seed(&old, &rows).await;
            close_generation(old, watch).await;
            let (hub, watch) = lab.open("shared");
            let e = entry(&s, vec![text("a"), text("b")]);
            assert!(matches!(load_suspended(&hub, e).await, Err(err) if err == SLOT_ERROR));
            batches(&hub, &[(&s.id, 1, &["a", "b"], false)]);
            resident(&hub, &s.id, &rows, 1);
            close_generation(hub, watch).await;
            lab.finish(0).await;
        }
    }

    fn perturb(
        h: &Hub,
        e: &SuspendedSession,
        rows: &[Message],
        s: &Arc<Session>,
        change: &str,
    ) -> Expected {
        let before = freeze(h, s);
        assert!(!before.force && !h.shutdown.is_cancelled());
        if change == "unload" {
            assert!(h.remove_session(&e.id).is_some_and(|v| Arc::ptr_eq(&v, s)));
            let other = {
                let st = s.lock();
                Session::new(
                    st.info.clone(),
                    rows[1..].to_vec(),
                    st.cfg.clone(),
                    false,
                    false,
                )
            };
            assert!(!Arc::ptr_eq(s, &other) && other.id == s.id && other.lock().run.is_none());
            check_lab_route(h, &other.lock());
            h.insert_session(other.clone());
            assert!(h.session(&e.id).is_some_and(|v| Arc::ptr_eq(&v, &other)));
            unchanged(h, &before);
            let current = freeze(h, &other);
            same_messages(&current.messages, &rows[1..]);
            assert!(
                current.queue.is_empty()
                    && current.shadow.is_none()
                    && !current.conflict
                    && !current.force
                    && !current.closed
                    && current.last.is_none()
            );
            return Expected::Replaced {
                original: freeze(h, s),
                current,
            };
        }

        let arrival = matches!(change, "queued" | "shadow").then(|| text("arrival"));
        let image = (change == "image").then(attachments::tests::picture);
        {
            let mut st = s.lock();
            match change {
                "control" => {}
                "base" => st.text_base = crate::store::TextBase::fresh(),
                "window" => st.window_start_seq = 0,
                "last" => st.last_run_id = Some(99),
                "remove" => {
                    assert!(st.messages.pop().is_some());
                }
                "append" => st.messages.extend_from_slice(&e.queue),
                "replace" => st.messages[1].id = "other".into(),
                "text" => {
                    st.messages[1].parts = vec![Part::Text {
                        text: "changed".into(),
                        time: 1,
                    }]
                }
                "image" => st.messages[1].parts.push(Part::Image {
                    image: image.clone().expect("image"),
                    name: None,
                }),
                "queued" => st.queue.push_back(arrival.clone().expect("arrival")),
                "shadow" => st.handoff_queue = Some(vec![arrival.clone().expect("arrival")].into()),
                "conflict" => st.text_base.mark_conflict(),
                "shutdown" => h.shutdown.cancel(),
                _ => unreachable!(),
            }
        }
        let draft = freeze(h, s);
        assert!(
            Arc::ptr_eq(&draft.base, &before.base) == (change != "base")
                && draft.window == u64::from(change != "window")
                && draft.last == (change == "last").then_some(99)
                && !draft.force
                && !draft.closed
                && draft.conflict == (change == "conflict")
                && h.shutdown.is_cancelled() == (change == "shutdown"),
            "intervention state"
        );
        let mut tail = rows[1..].to_vec();
        match change {
            "remove" => tail.truncate(1),
            "append" => tail.extend_from_slice(&e.queue),
            "replace" => tail[1].id = "other".into(),
            "text" => {
                tail[1].parts = vec![Part::Text {
                    text: "changed".into(),
                    time: 1,
                }]
            }
            "image" => tail[1].parts.push(Part::Image {
                image: image.expect("image"),
                name: None,
            }),
            _ => {}
        }
        same_messages(&draft.messages, &tail);
        same_messages(
            &draft.queue,
            if change == "queued" {
                arrival.as_slice()
            } else {
                &[]
            },
        );
        if change == "shadow" {
            same_messages(
                draft.shadow.as_deref().expect("arrival shadow"),
                arrival.as_slice(),
            );
        } else {
            assert!(draft.shadow.is_none());
        }
        Expected::Live(draft)
    }

    fn bound_trace(r: &UpdateResume, step: Step, change: &str) -> Vec<PrefixTrace> {
        use PrefixTrace::At;
        let mut checks = Vec::new();
        for e in &r.sessions {
            let keys: &[&str] = match e.queue[0].id.as_str() {
                "a" => &["a"],
                "b" => &["b"],
                _ => unreachable!(),
            };
            checks.push((e.id.as_str(), 1, keys, true));
        }
        if change == "control" {
            return dispatched(prefixes(&checks), 2, false);
        }
        if matches!(step, Step::WindowTaken | Step::PrefixReturned) {
            return prefixes(&checks[..1]);
        }
        let mut trace = prefixes(&checks);
        trace.push(At(Step::MembersReady));
        if step != Step::MembersReady {
            trace.push(At(Step::BeforeInstall(0)));
        }
        if step == Step::Installed(0) {
            trace.push(At(Step::Installed(0)));
            if change != "shutdown" {
                trace.push(At(Step::BeforeInstall(1)));
            }
        }
        trace
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queue_prefix_is_bound_until_install() {
        for reverse in [false, true] {
            for step in [
                Step::WindowTaken,
                Step::PrefixReturned,
                Step::MembersReady,
                Step::BeforeInstall(0),
                Step::Installed(0),
            ] {
                for change in [
                    "control", "base", "window", "last", "remove", "append", "replace", "text",
                    "image", "queued", "shadow", "conflict", "unload", "shutdown",
                ] {
                    let lab = Lab::new().await;
                    let (old, watch) = lab.open("shared");
                    let mut fixtures = Vec::new();
                    for id in ["a", "b"] {
                        let q = text(id);
                        let rows = if change == "append" {
                            history_tail(&[])
                        } else {
                            history_tail(std::slice::from_ref(&q))
                        };
                        let s = seed(&old, &rows).await;
                        fixtures.push((entry(&s, vec![q]), rows));
                    }
                    if reverse {
                        fixtures.reverse();
                    }
                    let mut r = pair(ref_proto::now_ms()).0;
                    r.sessions = fixtures.iter().map(|(e, _)| e.clone()).collect();
                    assert!(write_resume(&lab.dir, &r).is_ok());
                    close_generation(old, watch).await;
                    let (hub, watch) = lab.open("shared");
                    let c = observer(&hub);
                    let partial = step == Step::Installed(0);
                    let target = usize::from(partial || step == Step::MembersReady);
                    let early = matches!(step, Step::WindowTaken | Step::PrefixReturned);
                    let want = during(&hub, step, move |h| {
                        let (e, rows) = &fixtures[target];
                        let s = resident(h, &e.id, rows, 1);
                        let (peer, history) = &fixtures[1 - target];
                        let other = if early {
                            assert!(h.session(&peer.id).is_none());
                            Expected::Absent
                        } else if partial {
                            // The original first member has actually installed, not rolled back.
                            let first = h.session(&peer.id).expect("first installed");
                            {
                                let st = first.lock();
                                assert!(
                                    st.window_start_seq == 1
                                        && !st.closed
                                        && !st.text_base.conflicted()
                                        && st.force_persist
                                        && st.run.is_none()
                                        && st.last_run_id.is_none()
                                        && st.handoff_queue.is_none(),
                                    "first installation"
                                );
                                same_messages(&st.messages, &history[1..2]);
                                same_messages(
                                    &st.queue.iter().cloned().collect::<Vec<_>>(),
                                    &peer.queue,
                                );
                            }
                            Expected::FirstInstalled(freeze(h, &first))
                        } else {
                            let live = resident(h, &peer.id, history, 1);
                            Expected::Live(freeze(h, &live))
                        };
                        let changed = perturb(h, e, rows, &s, change);
                        if target == 0 {
                            [changed, other]
                        } else {
                            [other, changed]
                        }
                    })
                    .await;
                    let ok = change == "control";
                    expect_trace(&hub, &bound_trace(&r, step, change));
                    if ok {
                        delivered(&hub, &r, None).await;
                    } else {
                        refused(&hub, &c, &r, None, &want).await;
                    }
                    close_generation(hub, watch).await;
                    if ok {
                        lab.expect_members(&[&r.sessions[0].id, &r.sessions[1].id])
                            .await;
                    } else {
                        lab.finish(0).await;
                    }
                }
            }
        }
    }

    fn installed(hub: &Hub, c: &crate::hub::Conn, e: &SuspendedSession, window: u64) {
        let s = hub.session(&e.id).expect("installed");
        let st = s.lock();
        check_lab_route(hub, &st);
        assert!(st.window_start_seq == window && st.run.is_none() && st.last_run_id.is_none());
        assert!(json!(st.queue) == json!(e.queue));
        assert!(
            st.messages
                .iter()
                .all(|m| e.queue.iter().all(|q| m.id != q.id))
        );
        drop(st);
        let queues: Vec<_> = c
            .out
            .drain()
            .into_iter()
            .filter_map(|frame| match frame {
                ServerFrame::Event {
                    session_id,
                    event: SessionEvent::Queue { messages },
                } => {
                    assert!(session_id == e.id);
                    Some(messages)
                }
                ServerFrame::Event {
                    event: SessionEvent::Part { .. },
                    ..
                } => panic!("early part"),
                _ => None,
            })
            .collect();
        let mut expected = e.queue.clone();
        for m in &mut expected {
            m.strip_image_data();
        }
        assert!(queues.len() == 1 && json!(queues[0]) == json!(expected));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn queue_prefix_accepts_only_the_complete_suffix() {
        for mode in ["shared", "degraded", "text"] {
            for w in [0, 1] {
                for shape in [
                    "absent",
                    "exact",
                    "before",
                    "same",
                    "partial",
                    "reverse",
                    "middle",
                    "after",
                    "part",
                    "role",
                    "source",
                    "duplicate",
                ] {
                    let lab = Lab::new().await;
                    let (old, watch) = lab.open("shared");
                    let (a, b) = (text("a"), text("b"));
                    let mut q = vec![a.clone(), b.clone()];
                    let mut tail = q.clone();
                    let ok = matches!(shape, "absent" | "exact" | "before" | "same");
                    match shape {
                        "absent" => tail = vec![text("untouched")],
                        "exact" => {}
                        "before" => tail.insert(0, text("before")),
                        "same" => tail[0].id = "different".into(),
                        "partial" => tail.truncate(1),
                        "reverse" => tail.reverse(),
                        "middle" => tail.insert(1, text("middle")),
                        "after" => tail.push(text("after")),
                        "part" => tail[1].parts.push(Part::Text {
                            text: "more".into(),
                            time: 0,
                        }),
                        "role" => tail[1].role = Role::Assistant,
                        "source" => tail[0].source = MessageSource::Reminder,
                        "duplicate" => q[1] = a.clone(),
                        _ => unreachable!(),
                    }
                    if shape == "same" {
                        tail.truncate(1);
                    }
                    let rows = if w == 0 { tail } else { history_tail(&tail) };
                    let s = seed(&old, &rows).await;
                    let _peer = seed(&old, std::slice::from_ref(&a)).await;
                    let e = entry(&s, q);
                    let mut r = pair(ref_proto::now_ms()).0;
                    r.sessions.push(e.clone());
                    if ok {
                        assert!(write_resume(&lab.dir, &r).is_ok());
                    }
                    close_generation(old, watch).await;
                    let (hub, watch) = lab.open(mode);
                    let c = observer(&hub);
                    if ok {
                        let seen = c.clone();
                        during(&hub, Step::Installed(0), move |h| {
                            installed(h, &seen, &e, w)
                        })
                        .await;
                        batches(&hub, &[(&s.id, w, &["a", "b"], true)]);
                        delivered(&hub, &r, None).await;
                    } else {
                        assert!(
                            matches!(load_suspended(&hub, e).await, Err(err) if err == SLOT_ERROR)
                        );
                        resident(&hub, &s.id, &rows, w as usize);
                        assert!(hits(&hub, Step::PrefixReturned) == 0);
                    }
                    close_generation(hub, watch).await;
                    if ok {
                        let (hub, watch) = lab.open(mode);
                        restore_after_update(&hub).await;
                        assert!(hub.sessions().is_empty() && hits(&hub, Step::WindowTaken) == 0);
                        let live = crate::ops::get_or_load(&hub, &s.id)
                            .await
                            .unwrap_or_else(|_| panic!("reload"));
                        assert!(live.lock().queue.is_empty());
                        let saved = hub.store.load(&s.id).unwrap_or_else(|_| panic!("history"));
                        for id in ["a", "b"] {
                            assert!(saved.messages.iter().filter(|m| m.id == id).count() == 1);
                        }
                        close_generation(hub, watch).await;
                    }
                    if ok {
                        lab.expect_members(&[&s.id]).await;
                    } else {
                        lab.finish(0).await;
                    }
                }
            }
        }
        // Boundary at W itself after a real unreadable row (no fake summary).
        // Also exercise stopped-session text delivery without a claim.
        for hit in [false, true] {
            let lab = Lab::new().await;
            let (old, watch) = lab.open("shared");
            let rows = vec![text("old"), text("q")];
            let s = seed(&old, &rows).await;
            rewrite(&old, &s.id, &rows, false, true);
            close_generation(old, watch).await;
            let (hub, watch) = lab.open("shared");
            let c = observer(&hub);
            let q = if hit { text("old") } else { rows[1].clone() };
            let e = entry(&s, vec![q]);
            let result = load_suspended(&hub, e.clone()).await;
            assert!(result.is_ok() != hit);
            batches(&hub, &[(&s.id, 1, &[&e.queue[0].id], !hit)]);
            if !hit {
                installed(&hub, &c, &e, 1);
            }
            close_generation(hub, watch).await;
            lab.finish(0).await;
        }
        // F-1 is a projected reference. The public stopped path refuses it
        // before lookup, so isolate the existing resident predicate as well.
        let lab = Lab::new().await;
        let (old, watch) = lab.open("shared");
        let img = old
            .store
            .attachments()
            .unwrap_or_else(|_| panic!("depot"))
            .publish(attachments::tests::picture())
            .unwrap_or_else(|_| panic!("image"));
        let frozen = user_message(MessageSource::Human, "image".into(), vec![img]);
        let q = text("q");
        let rows = history_tail(&[frozen.clone(), q.clone()]);
        let s = seed(&old, &rows).await;
        close_generation(old, watch).await;
        let (hub, watch) = lab.open("text");
        let live = crate::ops::get_or_load(&hub, &s.id)
            .await
            .unwrap_or_else(|_| panic!("projection"));
        {
            let st = live.lock();
            assert!(
                st.window_start_seq == 1
                    && st.text_base.floor() == 3
                    && st.writable_from() == Some(2)
            );
            assert!(queue_start(&hub, &live, &st, &entry(&s, st.messages[1..].to_vec())).is_err());
        }
        assert!(load_suspended(&hub, entry(&s, vec![frozen])).await.is_err());
        assert!(hits(&hub, Step::WindowTaken) == 0);
        assert!(load_suspended(&hub, entry(&s, vec![q])).await.is_ok());
        assert!(hub.store.flush().is_ok() && !live.lock().text_base.conflicted());
        snapshot(&hub, &s.id, &rows, false);
        close_generation(hub, watch).await;
        lab.finish(0).await;
    }

    fn pin(hub: &Hub, r: &UpdateResume) -> Object {
        let scope = Scope::open(hub.opts.state_dir.as_deref().unwrap(), None)
            .unwrap_or_else(|_| panic!("scope"));
        assert!(attachments::verify_handoff(&hub.store, r, &scope).is_ok());
        pin_object(&hub.opts.data_dir).1
    }

    fn pin_object(data: &Path) -> (String, Object) {
        let path = data.join("attachments/.handoff");
        let mut names = path.read_dir().unwrap_or_else(|_| panic!("pin directory"));
        let name = names.next().and_then(Result::ok).expect("pin").file_name();
        assert!(names.next().is_none());
        let root = attachments::state_dir(&path).unwrap_or_else(|_| panic!("pin root"));
        let name = name.into_string().unwrap_or_else(|_| panic!("name"));
        let evidence = object(&root, &name).ok().flatten().expect("pin object");
        (name, evidence)
    }

    fn image_slots(
        dir: &Path,
        r: &UpdateResume,
        result: Option<&UpdateResultFile>,
    ) -> [Option<Object>; 2] {
        let root = attachments::state_dir(dir).unwrap_or_else(|_| panic!("slot root"));
        for name in [PENDING_FILE, CLAIMED_FILE] {
            assert!(
                object(&root, name)
                    .unwrap_or_else(|_| panic!("fence"))
                    .is_none(),
                "unexpected fence"
            );
        }
        let slots = [RESUME_FILE, RESULT_FILE]
            .map(|name| object(&root, name).unwrap_or_else(|_| panic!("read slot")));
        let resume = serde_json::to_vec(r).unwrap_or_else(|_| panic!("encode resume"));
        let feedback =
            result.map(|f| serde_json::to_vec(f).unwrap_or_else(|_| panic!("encode result")));
        assert!(
            slots[0].as_ref().map(|v| &v.1) == Some(&resume)
                && slots[1].as_ref().map(|v| &v.1) == feedback.as_ref(),
            "published bytes"
        );
        let now = ref_proto::now_ms();
        assert!(
            is_fresh(r.created_at_ms, now)
                && result.is_none_or(|f| is_fresh(f.created_at_ms, now)
                    && f.created_at_ms >= r.created_at_ms
                    && f.from_version == r.updated_from
                    && f.to_version == r.updated_to),
            "published pair"
        );
        slots
    }

    async fn unissued_image(
        hub: &Arc<Hub>,
        c: &crate::hub::Conn,
        r: &UpdateResume,
        result: Option<&UpdateResultFile>,
    ) {
        let dir = hub.opts.state_dir.as_deref().expect("state");
        let slots = image_slots(dir, r, result);
        let scope = Scope::open(dir, None).unwrap_or_else(|_| panic!("scope"));
        let lease = hub
            .store
            .reference_lease()
            .unwrap_or_else(|_| panic!("lease mode"));
        assert!(hub.store.attachments().is_err() && hub.sessions().is_empty());
        assert!(
            lock(&hub.update.recovery).is_none() && !hub.update.quarantined.load(Ordering::Acquire)
        );
        check_observer(hub, c);
        let rec = at_step(hub, Step::Observed, || {
            let rec = lock(&hub.update.recovery).clone().expect("observed owner");
            assert!(
                !rec.issued.load(Ordering::Acquire) && lock(&rec.incoming).is_none(),
                "early issue"
            );
            assert!(hub.store.reference_lease() == Ok(lease) && hub.store.attachments().is_err());
            let now = ref_proto::now_ms();
            assert!(
                Scope::open(dir, None).is_ok_and(|s| s.directory == scope.directory)
                    && is_fresh(r.created_at_ms, now)
                    && result.is_none_or(|f| is_fresh(f.created_at_ms, now))
            );
            assert!(
                attachments::verify_handoff(&hub.store, r, &scope).is_err(),
                "unexpected capability"
            );
            rec
        })
        .await;
        assert!(
            lock(&hub.update.claim_step.0).is_none(),
            "observation missed"
        );
        assert!(
            !rec.issued.load(Ordering::Acquire) && lock(&rec.incoming).is_none(),
            "issued reference"
        );
        assert!(
            calls(hub, IoPoint::BeforeCall).is_empty() && lock(&hub.update.claim_step.2).is_empty()
        );
        expect_trace(hub, &[]);
        assert!(hub.sessions().is_empty() && image_slots(dir, r, result) == slots);
        assert!(
            lock(&hub.update.recovery).is_none() && !hub.update.quarantined.load(Ordering::Acquire)
        );
        assert!(lock(&hub.update.state).restore_notice == Some(RestoreNotice::Before));
        let status = hub.update.status_for(true);
        assert!(
            !hub.update.last_open_allowed()
                && status.phase == UpdatePhase::Error
                && status.error.as_deref() == Some(SLOT_ERROR)
                && status.just_updated_from.is_none()
        );
        no_dispatch(hub, c, r, 0);
    }

    async fn image_case(image_first: bool, feedback: bool, mode: &str, fault: &str) {
        let lab = Lab::new().await;
        let (old, watch) = lab.open("shared");
        let rows = history_tail(&[]);
        seed(&old, &rows).await;
        seed(&old, &rows).await;
        let ordered = old.sessions();
        let i = usize::from(!image_first);
        let (image, plain) = (&ordered[i], &ordered[1 - i]);
        let [stub, other] = attachments::tests::same_size_pair(
            &old.store.attachments().unwrap_or_else(|_| panic!("depot")),
        );
        assert!(
            stub.is_stub() && other.is_stub() && stub.size == other.size && stub.id != other.id
        );
        let key = attachments::Key::parse(&stub).ok().flatten().expect("key");
        let mut q = user_message(MessageSource::Human, "image".into(), vec![stub]);
        q.id = "picture".into();
        let plain_q = text("plain");
        image.lock().queue.push_back(q.clone());
        plain.lock().queue.push_back(plain_q.clone());
        let r = suspend_for_apply(&old, &lab.dir, "1", ref_proto::APP_VERSION, None)
            .unwrap_or_else(|_| panic!("publish"))
            .commit();
        assert!(
            r.sessions.len() == 2
                && r.sessions[i].id == image.id
                && r.sessions[1 - i].id == plain.id
        );
        assert!(
            r.updated_from == "1"
                && r.updated_to == ref_proto::APP_VERSION
                && r.pending_update_tool.is_none()
        );
        same_messages(&r.sessions[i].queue, std::slice::from_ref(&q));
        same_messages(&r.sessions[1 - i].queue, &[plain_q]);
        drop(ordered);
        let result = feedback.then(|| pair(ref_proto::now_ms()).1);
        let feedback = result.as_ref();
        if let Some(f) = feedback {
            assert!(write_result(&lab.dir, f).is_ok());
        }
        let scope = Scope::open(&lab.dir, None).unwrap_or_else(|_| panic!("published scope"));
        let slots = image_slots(&lab.dir, &r, feedback);
        let before = pin_object(&old.opts.data_dir);
        assert!(pin(&old, &r) == before.1 && validate(&r, &scope, Some(&old.store)).is_ok());
        assert!(
            old.store
                .attachments()
                .unwrap_or_else(|_| panic!("publisher"))
                .read(&key)
                .is_ok()
        );
        for e in &r.sessions {
            snapshot(&old, &e.id, &rows, false);
        }
        close_generation(old, watch).await;

        let (hub, watch) = lab.open(mode);
        let c = observer(&hub);
        assert!(hub.sessions().is_empty() && image_slots(&lab.dir, &r, feedback) == slots);
        assert!(Scope::open(&lab.dir, None).is_ok_and(|s| s.directory == scope.directory));
        assert!(pin_object(&hub.opts.data_dir) == before);
        for e in &r.sessions {
            snapshot(&hub, &e.id, &rows, false);
        }
        if mode != "shared" {
            assert!(fault == "control" && hub.store.reference_lease() == Ok(mode == "degraded"));
            unissued_image(&hub, &c, &r, feedback).await;
            assert!(
                pin_object(&hub.opts.data_dir) == before
                    && image_slots(&lab.dir, &r, feedback) == slots
            );
            close_generation(hub, watch).await;
            // A fresh capable generation verifies the originals without claiming them.
            let (reader, watch) = lab.open("shared");
            assert!(pin(&reader, &r) == before.1 && pin_object(&reader.opts.data_dir) == before);
            assert!(
                reader
                    .store
                    .attachments()
                    .unwrap_or_else(|_| panic!("reader"))
                    .read(&key)
                    .is_ok()
            );
            assert!(image_slots(&lab.dir, &r, feedback) == slots && reader.sessions().is_empty());
            close_generation(reader, watch).await;
            lab.finish(0).await;
            return;
        }

        assert!(pin(&hub, &r) == before.1);
        assert!(
            hub.store
                .attachments()
                .unwrap_or_else(|_| panic!("reader"))
                .read(&key)
                .is_ok()
        );
        assert!(load_suspended(&hub, r.sessions[i].clone()).await.is_err());
        assert!(hits(&hub, Step::WindowTaken) == 0 && hub.sessions().is_empty());
        let victim = if fault == "text" { 1 - i } else { i };
        let mut checks = Vec::new();
        for (n, e) in r.sessions.iter().enumerate() {
            if fault == "stub" && n == i {
                break;
            }
            let ok = fault == "control" || n != victim;
            let ids: &[&str] = if n == i { &["picture"] } else { &["plain"] };
            checks.push((e.id.as_str(), 1, ids, ok));
            if !ok {
                break;
            }
        }
        let want: Vec<Expected> = if fault == "stub" {
            let Part::Image { image, .. } = &mut q.parts[1] else {
                panic!("image")
            };
            *image = other;
            let mut changed = rows.clone();
            changed.push(q);
            rewrite(&hub, &r.sessions[i].id, &changed, false, false);
            let want = (0..2)
                .map(|n| {
                    if n > i {
                        Expected::Absent
                    } else {
                        let source = if n == i { &changed } else { &rows };
                        Expected::Cold {
                            window: 1,
                            messages: source[1..].to_vec(),
                        }
                    }
                })
                .collect();
            restore_after_update(&hub).await;
            assert!(hub.session(&r.sessions[i].id).is_some());
            want
        } else {
            let mut winners = Vec::new();
            for e in &r.sessions {
                let live = crate::ops::get_or_load(&hub, &e.id)
                    .await
                    .unwrap_or_else(|_| panic!("reopen"));
                assert!(Arc::ptr_eq(&resident(&hub, &e.id, &rows, 1), &live));
                winners.push(live);
            }
            let expect = r.clone();
            let f = result.clone();
            let collide = fault != "control";
            during(&hub, Step::WindowTaken, move |h| {
                material(h, &expect, f.as_ref());
                for (e, live) in expect.sessions.iter().zip(&winners) {
                    assert!(Arc::ptr_eq(&resident(h, &e.id, &rows, 1), live));
                }
                if collide {
                    let e = &expect.sessions[victim];
                    let mut changed = rows.clone();
                    changed[0].id = e.queue[0].id.clone();
                    rewrite(h, &e.id, &changed, false, false);
                }
                winners
                    .iter()
                    .map(|live| {
                        let draft = freeze(h, live);
                        same_messages(&draft.messages, &rows[1..]);
                        Expected::Live(draft)
                    })
                    .collect()
            })
            .await
        };
        batches(&hub, &checks);
        if fault == "control" {
            expect_trace(&hub, &dispatched(prefixes(&checks), 2, true));
            delivered(&hub, &r, feedback).await;
            assert!(hits(&hub, Step::Retiring) == 1 && hits(&hub, Step::Immediate) == 1);
            assert!(
                lab.dir
                    .join("data/attachments/.handoff")
                    .read_dir()
                    .is_ok_and(|mut it| it.next().is_none())
            );
        } else {
            expect_trace(&hub, &prefixes(&checks));
            assert!(hits(&hub, Step::BeforeInstall(0)) == 0);
            refused(&hub, &c, &r, feedback, &want).await;
            assert!(pin(&hub, &r) == before.1 && pin_object(&hub.opts.data_dir) == before);
            assert!(
                hub.store
                    .attachments()
                    .unwrap_or_else(|_| panic!("reader"))
                    .read(&key)
                    .is_ok()
            );
        }
        close_generation(hub, watch).await;
        if fault == "control" {
            lab.expect_members(&[&r.sessions[0].id, &r.sessions[1].id])
                .await;
        } else {
            lab.finish(0).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prefix_failure_precedes_any_member_delivery() {
        for image_first in [true, false] {
            for feedback in [false, true] {
                for fault in ["control", "text", "image", "stub"] {
                    image_case(image_first, feedback, "shared", fault).await;
                }
                for mode in ["degraded", "text"] {
                    image_case(image_first, feedback, mode, "control").await;
                }
            }
        }
        let lab = Lab::new().await;
        let (old, watch) = lab.open("shared");
        let rows = history_tail(&[]);
        let s = seed(&old, &rows).await;
        let mut r = pair(ref_proto::now_ms()).0;
        r.sessions.push(entry(&s, vec![text("q")]));
        assert!(write_resume(&lab.dir, &r).is_ok());
        close_generation(old, watch).await;
        let (hub, watch) = lab.open("shared");
        let c = observer(&hub);
        let sid = s.id.clone();
        let want = during(&hub, Step::WindowTaken, move |h| {
            let live = resident(h, &sid, &rows, 1);
            let draft = freeze(h, &live);
            assert!(h.store.close().is_ok());
            [Expected::Live(draft)]
        })
        .await;
        // Close leaves a worker answering Err, not a lost reply.
        batches(&hub, &[(&s.id, 1, &["q"], false)]);
        expect_trace(&hub, &prefixes(&[(&s.id, 1, &["q"], false)]));
        refused(&hub, &c, &r, None, &want).await;
        close_generation(hub, watch).await;
        lab.finish(0).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prefix_empty_domain_still_validates_inputs() {
        let lab = Lab::new().await;
        let (hub, watch) = lab.open("shared");
        let s = seed(&hub, &[text("old")]).await;
        let pt = pending(&s.id);
        let empty = entry(&s, vec![]);
        let q = entry(&s, vec![text("q")]);
        let invalid = SuspendedSession {
            id: "bad@".into(),
            ..empty.clone()
        };
        let fail =
            |result: Result<(), String>| assert!(matches!(result, Err(e) if e == SLOT_ERROR));
        assert!(hub.store.close().is_ok());
        fail(check_queue_prefix(&hub, "other", 0, &empty, None).await);
        fail(check_queue_prefix(&hub, &s.id, 0, &empty, Some(&pending("other"))).await);
        batches(&hub, &[]);
        fail(check_queue_prefix(&hub, &invalid.id, 0, &invalid, None).await);
        fail(check_queue_prefix(&hub, &s.id, 0, &entry(&s, vec![text("!")]), None).await);
        fail(
            check_queue_prefix(&hub, &s.id, 0, &entry(&s, vec![text("q"), text("q")]), None).await,
        );
        fail(check_queue_prefix(&hub, &s.id, 0, &entry(&s, vec![text("p")]), Some(&pt)).await);
        fail(check_queue_prefix(&hub, &s.id, u64::MAX, &empty, None).await);
        assert!(
            check_queue_prefix(&hub, &s.id, 1, &empty, None)
                .await
                .is_ok()
        );
        assert!(
            check_queue_prefix(&hub, &s.id, 0, &empty, Some(&pt))
                .await
                .is_ok()
        );
        assert!(check_queue_prefix(&hub, &s.id, 0, &q, None).await.is_ok());
        assert!(hits(&hub, Step::PrefixWorker) == 0);
        fail(check_queue_prefix(&hub, &s.id, 1, &q, None).await);
        assert!(hits(&hub, Step::PrefixWorker) == 1);
        batches(
            &hub,
            &[
                (&invalid.id, 0, &[], false),
                (&s.id, 0, &["!"], false),
                (&s.id, 0, &["q", "q"], false),
                (&s.id, 0, &["p", "p"], false),
                (&s.id, u64::MAX, &[], false),
                (&s.id, 1, &[], true),
                (&s.id, 0, &["p"], true),
                (&s.id, 0, &["q"], true),
                (&s.id, 1, &["q"], false),
            ],
        );
        close_generation(hub, watch).await;
        lab.finish(0).await;

        // These are file-domain rejections, not prefix refusals. Bypass only
        // the writer, and prove that the recipient did inspect the original.
        for fault in ["sid", "mid", "caller", "version", "kind"] {
            let lab = Lab::new().await;
            let (hub, watch) = lab.open("shared");
            let a = seed(&hub, &[running()]).await;
            let b = seed(&hub, &[text("old")]).await;
            let mut r = pair(ref_proto::now_ms()).0;
            r.sessions = vec![entry(&a, vec![text("q")]), entry(&b, vec![text("w")])];
            r.pending_update_tool = Some(pending(&a.id));
            let scope = Scope::open(&lab.dir, None).unwrap_or_else(|_| panic!("scope"));
            assert!(validate(&r, &scope, Some(&hub.store)).is_ok());
            match fault {
                "sid" => r.sessions[1].id = a.id.clone(),
                "mid" => r.sessions[1].queue[0].id = "q".into(),
                "caller" => r.sessions[1].queue[0].id = "p".into(),
                "version" => r.updated_from = "other".into(),
                "kind" => r.sessions[0].kind = ResumeKind::Continue,
                _ => unreachable!(),
            }
            assert!(write_resume(&lab.dir, &r).is_err());
            publish_raw(&lab.dir, RESUME_FILE, &json!(r));
            at_step(&hub, Step::Observed, || {
                assert!(validate(&r, &scope, Some(&hub.store)).is_err());
            })
            .await;
            assert!(!hub.update.last_open_allowed() && lock(&hub.update.recovery).is_none());
            assert!(lock(&hub.update.claim_step.3).is_empty());
            let bytes =
                std::fs::read(lab.dir.join(RESUME_FILE)).unwrap_or_else(|_| panic!("unissued"));
            assert!(serde_json::from_slice::<serde_json::Value>(&bytes).ok() == Some(json!(r)));
            close_generation(hub, watch).await;
            lab.finish(0).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lost_prefix_worker_never_installs() {
        let lab = Lab::new().await;
        let (old, watch) = lab.open("shared");
        let rows = history_tail(&[]);
        let s = seed(&old, &rows).await;
        let mut r = pair(ref_proto::now_ms()).0;
        r.sessions.push(entry(&s, vec![text("q")]));
        assert!(write_resume(&lab.dir, &r).is_ok());
        close_generation(old, watch).await;
        let (hub, watch) = lab.open("shared");
        let c = observer(&hub);
        hub.update
            .claim_step
            .arm(Step::PrefixWorker, || panic!("lost prefix worker"));
        tokio::time::timeout(WAIT, restore_after_update(&hub))
            .await
            .unwrap_or_else(|_| panic!("restore timeout"));
        assert!(matches!(
            &lock(&hub.update.claim_step.3)[..],
            [
                PrefixTrace::At(Step::WindowTaken),
                PrefixTrace::At(Step::PrefixWorker),
                PrefixTrace::JoinFailed,
            ]
        ));
        resident(&hub, &s.id, &rows, 1);
        let want = [Expected::Cold {
            window: 1,
            messages: rows[1..].to_vec(),
        }];
        refused(&hub, &c, &r, None, &want).await;
        close_generation(hub, watch).await;
        lab.finish(0).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn caller_must_stay_unique_at_its_original_position() {
        let lab = Lab::new().await;
        let (hub, watch) = lab.open("shared");
        let s = seed(&hub, &[running(), text("other")]).await;
        let e = entry(&s, vec![]);
        let pt = pending(&s.id);
        let checked = preflight_session(&hub, &e, Some(&pt))
            .await
            .unwrap_or_else(|_| panic!("resident"));
        assert!(checked.caller_index == Some(0) && install_queue(&hub, &checked).is_ok());
        s.lock().messages.swap(0, 1);
        assert!(pending_matches(&s.lock(), &pt, true));
        assert!(install_queue(&hub, &checked).is_err());
        s.lock().messages[0] = running();
        assert!(preflight_session(&hub, &e, Some(&pt)).await.is_err());
        s.lock().messages.remove(1);
        s.lock().messages[0] = text("other");
        assert!(preflight_session(&hub, &e, Some(&pt)).await.is_err());
        batches(
            &hub,
            &[
                (&s.id, 0, &["p"], true),
                (&s.id, 0, &["p"], true),
                (&s.id, 0, &["p"], true),
            ],
        );
        close_generation(hub, watch).await;
        lab.finish(0).await;
    }

    fn calls(hub: &Hub, point: IoPoint) -> Vec<SlotOp> {
        lock(&hub.update.claim_step.2)
            .iter()
            .filter(|(_, p)| *p == point)
            .map(|(op, _)| *op)
            .collect()
    }

    #[derive(Debug, PartialEq, Eq)]
    enum SwapEvidence {
        Replaced,
        Reappeared,
        FixtureError,
        #[cfg(windows)]
        Denied,
    }

    type Object = ((u64, u64), Vec<u8>);

    fn object(parent: &Arc<StateDir>, name: &str) -> anyhow::Result<Option<Object>> {
        let Some(file) = slot(parent.slot_file(name))? else {
            return Ok(None);
        };
        Ok(Some((file.test_id(), slot(file.read(MAX_RESUME))?)))
    }

    fn swap_observed(target: &Path, replacement: &Path, expected_missing: bool) -> SwapEvidence {
        swap_by(target, replacement, expected_missing, |src, dst| {
            std::fs::rename(src, dst)
        })
    }

    fn swap_by(
        target: &Path,
        replacement: &Path,
        expected_missing: bool,
        mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    ) -> SwapEvidence {
        let mut run = || -> anyhow::Result<SwapEvidence> {
            let root = target.parent().context("target")?;
            let dir = slot(attachments::state_dir(root))?;
            let src = slot(attachments::state_dir(
                replacement.parent().context("source")?,
            ))?;
            let name = target
                .file_name()
                .and_then(|s| s.to_str())
                .context("name")?;
            let leaf = replacement
                .file_name()
                .and_then(|s| s.to_str())
                .context("leaf")?;
            let copy = object(&src, leaf)?.context("missing replacement")?;
            let old = object(&dir, name)?;
            ensure!(old.is_none() == expected_missing && object(&dir, "backup")?.is_none());
            if let Some(original) = &old {
                ensure!(
                    original.0 != copy.0
                        && target.metadata()?.permissions()
                            == replacement.metadata()?.permissions()
                );
                if let Err(e) = rename(target, &root.join("backup")) {
                    #[cfg(windows)]
                    if matches!(e.raw_os_error(), Some(5 | 32))
                        && object(&dir, name)? == old
                        && object(&dir, "backup")?.is_none()
                        && object(&src, leaf)? == Some(copy)
                    {
                        return Ok(SwapEvidence::Denied);
                    }
                    return Err(e.into());
                }
            }
            ensure!(object(&dir, name)?.is_none());
            rename(replacement, target)?;
            ensure!(
                object(&dir, "backup")? == old
                    && object(&dir, name)? == Some(copy)
                    && object(&src, leaf)?.is_none()
            );
            Ok(if expected_missing {
                SwapEvidence::Reappeared
            } else {
                SwapEvidence::Replaced
            })
        };
        run().unwrap_or(SwapEvidence::FixtureError)
    }

    #[test]
    fn swap_requires_two_successful_moves() {
        for fail_at in 1..=2 {
            let dir = temp_dir("swap-control");
            let target = resume_path(&dir);
            let replacement = dir.join("copy");
            write_resume(&dir, &pair(ref_proto::now_ms()).0).unwrap();
            std::fs::copy(&target, &replacement).unwrap();
            let mut moves = 0;
            let evidence = swap_by(&target, &replacement, false, |src, dst| {
                moves += 1;
                if moves == fail_at {
                    std::fs::rename(src, dir.join("absent").join("never"))
                } else {
                    std::fs::rename(src, dst)
                }
            });
            assert_eq!(moves, fail_at);
            assert_eq!(evidence, SwapEvidence::FixtureError);
            assert!(replacement.exists() && target.exists() == (fail_at == 1));
            assert_eq!(dir.join("backup").exists(), fail_at == 2);
            std::fs::remove_dir_all(dir).unwrap();
        }
        // A different step is not evidence, even if the callback was armed.
        let step = Breakpoint::default();
        let (tx, rx) = std::sync::mpsc::channel();
        step.arm(Step::Observed, move || {
            tx.send(()).unwrap();
            Ok(())
        });
        step.hit(Step::BeforeRename).unwrap();
        drop(step);
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn portable_changed_queue_version_or_missing_report_cannot_win() {
        for step in [
            Step::Observed,
            Step::BeforeRename,
            Step::Renamed,
            Step::BeforeFeedback,
        ] {
            let renamed = matches!(step, Step::Renamed | Step::BeforeFeedback);
            for change in ["queue", "version", "missing"] {
                let dir = temp_dir("changed");
                let hub = receiver(&dir);
                let (mut a, r) = pair(ref_proto::now_ms());
                write_resume(&dir, &a).unwrap();
                write_result(&dir, &r).unwrap();
                let parent = slot(attachments::state_dir(&dir)).unwrap();
                let original = object(&parent, RESUME_FILE).unwrap();
                let report = object(&parent, RESULT_FILE).unwrap();
                let name = if renamed { CLAIMED_FILE } else { RESUME_FILE };
                if change == "missing" {
                    at_step(&hub, step, || {
                        std::fs::rename(result_path(&dir), dir.join("backup")).unwrap();
                        assert!(object(&parent, RESULT_FILE).unwrap().is_none());
                    })
                    .await;
                    assert!(object(&parent, "backup").unwrap() == report);
                    assert!(object(&parent, name).unwrap() == original);
                } else {
                    if change == "queue" {
                        a.sessions.push(SuspendedSession {
                            id: "ses_other".into(),
                            kind: ResumeKind::None,
                            queue: vec![user_message(
                                MessageSource::Human,
                                "different".into(),
                                vec![],
                            )],
                        });
                    } else {
                        a.updated_to = "other".into();
                    }
                    publish_raw(&dir, "copy", &serde_json::to_value(&a).unwrap());
                    let copy = object(&parent, "copy").unwrap();
                    let evidence = at_step(&hub, step, || {
                        swap_observed(&dir.join(name), &dir.join("copy"), false)
                    })
                    .await;
                    assert_eq!(evidence, SwapEvidence::Replaced);
                    assert!(object(&parent, "backup").unwrap() == original);
                    assert!(object(&parent, name).unwrap() == copy);
                    assert!(object(&parent, RESULT_FILE).unwrap() == report);
                }
                let expected = if renamed {
                    vec![SlotOp::Rename]
                } else {
                    vec![]
                };
                assert_eq!(calls(&hub, IoPoint::BeforeCall), expected);
                assert_eq!(calls(&hub, IoPoint::ReturnedOk), expected);
                assert_eq!(hub.update.quarantined.load(Ordering::Acquire), renamed);
                assert!(hub.update.status_for(true).error.as_deref() == Some(SLOT_ERROR));
                drop(parent);
                hub.store.close().unwrap();
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    enum Race {
        Smoke,
        Release,
        Exhaust,
        Interrupt,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum End {
        Win,
        Empty,
        Timeout,
        Interrupted,
        Fenced,
    }

    // No paths come from the peer. A fresh, checked and sealed invitation in
    // the private cwd pins the round independently of the loopback connection.
    #[derive(Serialize, Deserialize)]
    struct Invitation {
        race: Race,
        reverse: bool,
        port: u16,
        pid: u32,
        answer: String,
        mid: String,
        now: i64,
        state: (u64, u64),
        data: (u64, u64),
        lock: (u64, u64),
        original: (u64, u64),
    }

    fn race_hub(dir: &Path) -> (Arc<Hub>, w3_db::Watch) {
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.config_dir = None;
        opts.is_mock = true;
        opts.config_loader = Arc::new(|_| Config::default());
        opts.state_dir = Some(dir.into());
        let watch = w3_db::arm(&opts.data_dir).expect("store generation");
        let hub = Hub::new(opts);
        #[cfg(windows)]
        assert!(
            matches!(hub.update.checked_scope(), Ok(None)),
            "portable route"
        );
        assert!(
            hub.store.path == dir.join("data").join("ref.db") && hub.update.last_open_allowed()
        );
        (hub, watch)
    }

    impl Invitation {
        fn same_slot(&self, dir: &Path, leaf: Option<&str>) {
            let state = attachments::state_dir(dir).unwrap_or_else(|_| panic!("state identity"));
            let data = attachments::state_dir(&dir.join("data"))
                .unwrap_or_else(|_| panic!("data identity"));
            let file = state
                .slot_file("update-resume.lock")
                .ok()
                .flatten()
                .expect("lock file");
            assert!(
                state.id() == self.state && data.id() == self.data && file.test_id() == self.lock
            );
            let bytes = serde_json::to_vec(&pair(self.now).0).unwrap_or_else(|_| panic!("encode"));
            for name in [RESUME_FILE, RESULT_FILE, PENDING_FILE, CLAIMED_FILE] {
                let actual = object(&state, name).unwrap_or_else(|_| panic!("slot read"));
                let expected = (Some(name) == leaf).then_some((self.original, bytes.clone()));
                assert!(actual == expected, "slot changed");
            }
            assert!(file.verify().is_ok() && data.verify().is_ok());
        }

        fn same_store(&self, hub: &Hub) {
            let saved = hub
                .store
                .load("ses_witness")
                .unwrap_or_else(|_| panic!("store sentinel"));
            assert!(
                saved.info.id == "ses_witness"
                    && saved.messages.len() == 1
                    && saved.messages[0].id == self.mid
                    && saved.messages[0].raw_text() == "prompt"
                    && hub.sessions().is_empty(),
                "wrong store"
            );
        }

        fn ends(&self, holder: bool) -> (End, End) {
            let pair = match self.race {
                Race::Release => (End::Win, End::Empty),
                Race::Exhaust => (End::Win, End::Timeout),
                Race::Interrupt => (End::Interrupted, End::Fenced),
                Race::Smoke => unreachable!(),
            };
            if holder { pair } else { (pair.1, pair.0) }
        }

        fn proof(&self, hub: &Hub, end: End) {
            use LockProof::*;
            let mut want = vec![Verified(self.lock)];
            match end {
                End::Timeout => want = vec![Failed(attachments::Failure::Unavailable)],
                End::Fenced => want.push(Fence(self.original)),
                End::Empty => want.extend([Snapshot(None, false), At(Step::Observed)]),
                End::Win | End::Interrupted => {
                    want.extend([
                        Snapshot(Some(self.original), false),
                        At(Step::Observed),
                        Issue,
                        At(Step::Renamed),
                    ]);
                    if end == End::Win {
                        want.push(Issue);
                    }
                }
            }
            assert!(*lock(&hub.update.claim_step.5) == want, "inbound order");
        }

        fn verdict(&self, hub: &Hub, end: End) {
            self.proof(hub, end);
            let ops: &[SlotOp] = match end {
                End::Win => &[SlotOp::Rename, SlotOp::Claimed],
                End::Interrupted => &[SlotOp::Rename],
                _ => &[],
            };
            for point in [
                IoPoint::BeforeCall,
                IoPoint::ReturnedOk,
                IoPoint::BeforeSync,
                IoPoint::AfterSync,
            ] {
                assert!(calls(hub, point) == ops, "claim I/O");
            }
            let update = &hub.update;
            let hard = end == End::Interrupted;
            let before = matches!(end, End::Timeout | End::Fenced);
            let ok = !hard && !before;
            let status = update.status_for(true);
            assert!(status.just_updated_from.as_deref() == (end == End::Win).then_some("1"));
            assert!(status.error.as_deref() == (!ok).then_some(SLOT_ERROR));
            assert!(
                status.phase
                    == if ok {
                        UpdatePhase::Idle
                    } else {
                        UpdatePhase::Error
                    }
            );
            assert!(
                update.last_open_allowed() == ok
                    && update.is_busy() == hard
                    && update.session_edit().is_ok() != hard
                    && update.quarantined.load(Ordering::Acquire) == hard
            );
            {
                let state = lock(&update.state);
                assert!(
                    !state.restoring
                        && state.restore_id.is_none()
                        && state.restore_tail.strong_count() == 0
                        && state.restore_notice == before.then_some(RestoreNotice::Before)
                );
            }
            if hard {
                material(hub, &pair(self.now).0, None);
            } else {
                assert!(lock(&update.recovery).is_none());
            }
            assert!(hits(hub, Step::MembersReady) == usize::from(end == End::Win));
            let leaf = match end {
                End::Timeout => Some(RESUME_FILE),
                End::Interrupted | End::Fenced => Some(CLAIMED_FILE),
                _ => None,
            };
            self.same_slot(hub.opts.state_dir.as_deref().expect("state"), leaf);
        }
    }

    // Consume the real event stream exactly once. Neither an I/O error nor
    // losing the producer before the single terminal event is an expiry.
    fn finish_lock(
        hub: &Hub,
        rx: std::sync::mpsc::Receiver<LockEvent>,
        id: (u64, u64),
        first: Option<LockEvent>,
        end: End,
    ) -> u32 {
        use std::sync::mpsc::TryRecvError;
        assert!(lock(&hub.update.claim_step.4).take().is_some());
        let mut blocked = 0;
        let mut events = first.into_iter().chain(rx.try_iter());
        let last = loop {
            let event = events.next().expect("missing terminal lock result");
            if event != LockEvent::Blocked(id) {
                break event;
            }
            blocked += 1;
        };
        assert!(
            last != LockEvent::OtherError,
            "try_lock I/O failure, not contention"
        );
        assert!(
            last == if end == End::Timeout {
                LockEvent::Expired(id)
            } else {
                LockEvent::Acquired(id)
            }
        );
        assert!(
            events.next().is_none() && matches!(rx.try_recv(), Err(TryRecvError::Disconnected))
        );
        blocked
    }

    use futures_util::FutureExt;
    use std::panic::AssertUnwindSafe;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::{Instant as RaceTime, timeout_at};

    fn watch_lock(hub: &Hub) -> std::sync::mpsc::Receiver<LockEvent> {
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(lock(&hub.update.claim_step.4).replace(tx).is_none());
        rx
    }

    async fn read_end(
        socket: &mut TcpStream,
        expected: End,
        contended: Option<bool>,
    ) -> anyhow::Result<()> {
        ensure!(
            socket.read_u8().await? == expected as u8,
            "wrong peer outcome"
        );
        let count = socket.read_u32().await?;
        ensure!(
            contended.is_none_or(|blocked| blocked == (count > 0)),
            "wrong peer count"
        );
        Ok(())
    }

    fn within_lock_window(start: Instant, end: Instant) -> bool {
        end.checked_duration_since(start)
            .is_some_and(|d| d < Duration::from_secs(3))
    }

    #[test]
    fn portable_lock_window_is_strict() {
        let start = Instant::now();
        let limit = start + Duration::from_secs(3);
        let ns = Duration::from_nanos(1);
        assert!(within_lock_window(start, limit - ns));
        assert!(!within_lock_window(start, limit));
        assert!(!within_lock_window(start, limit + ns));
        assert!(!within_lock_window(start, start + Duration::from_secs(4)));
        assert!(!within_lock_window(limit, start));
    }

    enum RaceTask {
        Idle,
        Running(tokio::task::JoinHandle<()>),
        Joined(bool),
    }

    impl RaceTask {
        async fn join(&mut self) -> anyhow::Result<()> {
            let Self::Running(handle) = self else {
                anyhow::bail!("no pending restore")
            };
            // Cancellation leaves the handle here. Record Ready before propagating even a JoinError.
            let result = handle.await;
            *self = Self::Joined(result.is_ok());
            result?;
            Ok(())
        }

        async fn retired(&mut self, hub: &Hub) -> bool {
            if matches!(self, Self::Running(_)) {
                let deadline = RaceTime::now() + WAIT;
                if !matches!(timeout_at(deadline, self.join()).await, Ok(Ok(())))
                    || RaceTime::now() >= deadline
                {
                    return false;
                }
            }
            // The public waiter can return even after losing its inner owner.
            if !matches!(self, Self::Idle | Self::Joined(true)) {
                return false;
            }
            let state = lock(&hub.update.state);
            !state.restoring && state.restore_id.is_none() && state.restore_tail.strong_count() == 0
        }
    }

    // A dropped release or timed-out gate always continues normally. Only a
    // deliberate release of the Renamed gate injects the interruption.
    async fn drive_claim(
        hub: &Arc<Hub>,
        invite: &Invitation,
        child: bool,
        socket: &mut TcpStream,
        task: &mut RaceTask,
    ) -> anyhow::Result<()> {
        const READY: u8 = 10;
        const GO: u8 = 11;
        const HELD: u8 = 12;
        const BLOCKED: u8 = 13;
        let dir = hub.opts.state_dir.as_deref().context("state")?;
        invite.same_slot(dir, Some(RESUME_FILE));
        if child {
            invite.same_store(hub);
        } // parent checked before spawn
        let smoke = invite.race == Race::Smoke;
        let holder = child == invite.reverse;
        let interrupt = invite.race == Race::Interrupt;
        let exhaust = invite.race == Race::Exhaust;
        let rx = watch_lock(hub);
        if child {
            socket.write_u8(READY).await?;
            ensure!(socket.read_u8().await? == GO);
        } else {
            ensure!(socket.read_u8().await? == READY);
            socket.write_u8(GO).await?;
        }
        let start = |task: &mut RaceTask| {
            assert!(matches!(task, RaceTask::Idle), "duplicate restore");
            let h = hub.clone();
            *task = RaceTask::Running(tokio::spawn(async move { restore_after_update(&h).await }));
        };
        let mut first = None;
        let timed = !holder && matches!(invite.race, Race::Release | Race::Interrupt);
        let mut t0 = None;
        if smoke {
            start(task);
        } else if holder {
            let (signal, reached) = tokio::sync::oneshot::channel();
            let (release, gate) = std::sync::mpsc::channel();
            let (confirm, released) = tokio::sync::oneshot::channel();
            let step = if interrupt {
                Step::Renamed
            } else {
                Step::Observed
            };
            hub.update.claim_step.arm(step, move || {
                let granted = signal.send(()).is_ok() && gate.recv_timeout(WAIT).is_ok();
                if confirm.send(granted).is_ok() && granted && interrupt {
                    anyhow::bail!("controlled stop after rename");
                }
                Ok(())
            });
            start(task);
            reached.await?;
            let acquired = rx.try_recv()?;
            ensure!(acquired == LockEvent::Acquired(invite.lock));
            first = Some(acquired);
            let leaf = if interrupt { CLAIMED_FILE } else { RESUME_FILE };
            invite.same_slot(dir, Some(leaf));
            if interrupt {
                invite.proof(hub, End::Interrupted);
                material(hub, &pair(invite.now).0, None);
            } else {
                use LockProof::*;
                ensure!(
                    *lock(&hub.update.claim_step.5)
                        == [
                            Verified(invite.lock),
                            Snapshot(Some(invite.original), false),
                            At(Step::Observed)
                        ]
                );
                let rec = lock(&hub.update.recovery).clone().context("owner")?;
                ensure!(!rec.issued.load(Ordering::Acquire) && lock(&rec.incoming).is_none());
            }
            socket.write_u8(HELD).await?;
            ensure!(socket.read_u8().await? == BLOCKED);
            if exhaust {
                // Peer has checked Before, editable, zero observation and the original A.
                read_end(socket, End::Timeout, Some(true)).await?;
                invite.same_slot(dir, Some(RESUME_FILE));
            }
            release.send(()).map_err(|_| anyhow::anyhow!("lost gate"))?;
            ensure!(released.await?, "gate expired");
        } else {
            ensure!(socket.read_u8().await? == HELD);
            // Bound the entire contender attempt locally: even a late retry can return Ok.
            t0 = timed.then(Instant::now);
            start(task);
            // Poll only until the first real result. Never sleep to infer contention
            // or wait synchronously on the runtime driving the restore.
            let event = loop {
                match rx.try_recv() {
                    Ok(event) => break event,
                    Err(std::sync::mpsc::TryRecvError::Empty) if matches!(&*task, RaceTask::Running(handle) if !handle.is_finished()) =>
                    {
                        tokio::task::yield_now().await;
                    }
                    _ => anyhow::bail!("missing first attempt"),
                }
            };
            assert!(
                event != LockEvent::OtherError,
                "initial try_lock I/O failure"
            );
            ensure!(
                event == LockEvent::Blocked(invite.lock)
                    && lock(&hub.update.claim_step.5).is_empty()
            );
            first = Some(event);
            socket.write_u8(BLOCKED).await?;
        }
        task.join().await?;
        let t1 = timed.then(Instant::now);
        ensure!(lock(&hub.update.claim_step.0).is_none(), "gate missed");
        let (end, other) = if smoke {
            if hub.update.status_for(true).just_updated_from.is_some() {
                (End::Win, End::Empty)
            } else {
                (End::Empty, End::Win)
            }
        } else {
            invite.ends(holder)
        };
        let count = finish_lock(hub, rx, invite.lock, first, end);
        ensure!(smoke || (count > 0) != holder, "wrong local count");
        invite.verdict(hub, end);
        if timed {
            ensure!(
                t0.zip(t1).is_some_and(|(a, b)| within_lock_window(a, b)),
                "claim outside lock window"
            );
        }
        socket.write_u8(end as u8).await?;
        socket.write_u32(count).await?;
        socket.shutdown().await?;
        if !(holder && exhaust) {
            read_end(socket, other, (!smoke).then_some(holder)).await?;
        }
        ensure!(socket.read(&mut [0]).await? == 0, "extra terminal");
        Ok(())
    }

    // Timeout cancels only the controller. Drop its gate and socket first;
    // never abort the public waiter and mistake a detached owner for exit.
    async fn race_peer(
        hub: &Arc<Hub>,
        invite: &Invitation,
        child: bool,
        mut socket: TcpStream,
        deadline: RaceTime,
        task: &mut RaceTask,
    ) -> bool {
        let drive = drive_claim(hub, invite, child, &mut socket, task);
        let result = AssertUnwindSafe(timeout_at(deadline, drive))
            .catch_unwind()
            .await;
        drop(socket);
        let passed = matches!(result, Ok(Ok(Ok(())))) && matches!(task, RaceTask::Joined(true));
        assert!(task.retired(hub).await, "restore did not retire");
        drop(lock(&hub.update.claim_step.4).take());
        passed && RaceTime::now() < deadline
    }

    const RACE_SMOKE: &str = "update::resume::tests::portable_processes_have_one_winner";
    const RACE_LOCK: &str = "update::resume::tests::portable_processes_contend_on_claim_lock";
    const INVITE: &str = "claim-invite";

    fn race_suffix(text: &str) -> bool {
        text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }

    // --skip carries a non-test name to libtest, not a directory. No env
    // variable (including the former barrier port) selects a child or a path.
    async fn race_child(key: &str) -> bool {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let Some(tag) = args.last().and_then(|a| a.to_str()) else {
            return false;
        };
        let Some(nonce) = tag.strip_prefix("ref-claim-child-") else {
            return false;
        };
        assert!(
            args.len() == 4
                && args[0] == "--exact"
                && args[1] == key
                && args[2] == "--skip"
                && race_suffix(nonce),
            "bad child arguments"
        );
        let deadline = RaceTime::now() + WAIT;
        let dir = std::env::current_dir().unwrap_or_else(|_| panic!("cwd"));
        let tmp = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target/tmp");
        let parent = dir.parent().expect("fixture");
        assert!(
            parent.parent() == Some(tmp.as_path())
                && parent
                    .file_name()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.strip_prefix("ref-ops-"))
                    .is_some_and(race_suffix)
                && dir == parent.join(tag),
            "wrong fixture"
        );
        let root = attachments::state_dir(&dir).unwrap_or_else(|_| panic!("private root"));
        let file = root
            .slot_file(INVITE)
            .ok()
            .flatten()
            .expect("missing invitation");
        let record = file
            .read(4096)
            .unwrap_or_else(|_| panic!("invitation read"));
        let invite: Invitation =
            serde_json::from_slice(&record).unwrap_or_else(|_| panic!("invitation"));
        assert!(
            race_suffix(&invite.answer)
                && (key == RACE_SMOKE) == (invite.race == Race::Smoke)
                && invite.pid != std::process::id()
                && root.id() == invite.state
        );
        let socket = timeout_at(deadline, async {
            let mut socket =
                TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, invite.port)).await?;
            socket.write_all(nonce.as_bytes()).await?;
            socket.write_u32(std::process::id()).await?;
            let mut answer = [0; 32];
            socket.read_exact(&mut answer).await?;
            ensure!(
                answer.as_slice() == invite.answer.as_bytes()
                    && socket.read_u32().await? == invite.pid
            );
            Ok::<_, anyhow::Error>(socket)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .expect("parent handshake");
        // Do not open even the Store before the live parent matches this round.
        assert!(file.verify().is_ok() && root.verify().is_ok());
        invite.same_slot(&dir, Some(RESUME_FILE));
        let (hub, watch) = race_hub(&dir);
        let mut task = RaceTask::Idle;
        let passed = race_peer(&hub, &invite, true, socket, deadline, &mut task).await;
        close_generation(hub, watch).await;
        assert!(passed, "child claim protocol");
        true
    }

    async fn race_round(key: &str, race: Race, reverse: bool) {
        #[cfg(windows)]
        let system = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .expect("missing SystemRoot");
        let (root, _) = crate::ops::tests::fixture(false).await;
        // One ticket vetoes recursive cleanup on any failure, including setup and teardown.
        let active = root.task();
        let nonce = crate::util::random_hex(32);
        let tag = format!("ref-claim-child-{nonce}");
        let dir = root.opts.data_dir.join(&tag);
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        assert!(builder.create(&dir).is_ok() && builder.create(dir.join("data")).is_ok());
        let state = attachments::state_dir(&dir).unwrap_or_else(|_| panic!("private state"));
        let data =
            attachments::state_dir(&dir.join("data")).unwrap_or_else(|_| panic!("private data"));
        assert!(state.id().0 == data.id().0 && state.id() != data.id());
        let (hub, watch) = race_hub(&dir);
        let mid = crate::util::random_hex(32);
        let sentinel = test_session(
            "ses_witness",
            dir.to_str().expect("cwd"),
            SessionStatus::Idle,
            vec![text(&mid)],
        );
        hub.store.save(sentinel.persisted());
        assert!(hub.store.flush().is_ok());
        let now = ref_proto::now_ms();
        assert!(write_resume(&dir, &pair(now).0).is_ok());
        let barrier = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap_or_else(|_| panic!("loopback"));
        let invite = Invitation {
            race,
            reverse,
            port: barrier
                .local_addr()
                .unwrap_or_else(|_| panic!("barrier"))
                .port(),
            pid: std::process::id(),
            answer: crate::util::random_hex(32),
            mid,
            now,
            state: state.id(),
            data: data.id(),
            lock: state
                .slot_file("update-resume.lock")
                .ok()
                .flatten()
                .expect("lock")
                .test_id(),
            original: state
                .slot_file(RESUME_FILE)
                .ok()
                .flatten()
                .expect("resume")
                .test_id(),
        };
        invite.same_store(&hub);
        invite.same_slot(&dir, Some(RESUME_FILE));
        let bytes = serde_json::to_vec(&invite).unwrap_or_else(|_| panic!("encode"));
        let marker = state
            .publish_slot(INVITE, &bytes, || state.verify())
            .ok()
            .expect("invitation");
        let marker_id = marker.test_id();
        drop(marker);
        let deadline = RaceTime::now() + WAIT;
        let spawn = {
            let mut cmd = tokio::process::Command::new(
                std::env::current_exe().unwrap_or_else(|_| panic!("test binary")),
            );
            cmd.args(["--exact", key, "--skip", &tag])
                .current_dir(&dir)
                .env_clear();
            #[cfg(windows)]
            cmd.env("SystemRoot", system);
            cmd.stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
        };
        let mut task = RaceTask::Idle;
        let Ok(mut child) = spawn else {
            assert!(task.retired(&hub).await, "unexpected restore before spawn");
            close_generation(hub, watch).await;
            panic!("start child");
        };
        let pid = child.id();
        let run = AssertUnwindSafe(async {
            let connected = timeout_at(deadline, async {
                let (mut socket, peer) = barrier.accept().await?;
                let mut challenge = [0; 32];
                socket.read_exact(&mut challenge).await?;
                let remote = socket.read_u32().await?;
                ensure!(
                    peer.ip().is_loopback()
                        && challenge.as_slice() == nonce.as_bytes()
                        && Some(remote) == pid
                        && remote != invite.pid
                );
                socket.write_all(invite.answer.as_bytes()).await?;
                socket.write_u32(invite.pid).await?;
                Ok::<_, anyhow::Error>(socket)
            })
            .await;
            let Ok(Ok(socket)) = connected else {
                assert!(
                    task.retired(&hub).await,
                    "unexpected restore before handshake"
                );
                return false;
            };
            race_peer(&hub, &invite, false, socket, deadline, &mut task).await
        })
        .catch_unwind()
        .await;
        drop(barrier);
        // kill_on_drop is only a backstop. Observe an exit even on timeout,
        // protocol failure or unwind, before closing the generation or sweeping.
        let status = timeout_at(deadline, child.wait()).await;
        let exited = match status {
            Ok(Ok(status)) => status.success() && RaceTime::now() < deadline,
            _ => {
                let killed = child.start_kill();
                let reaped = tokio::time::timeout(WAIT, child.wait()).await;
                assert!(matches!(reaped, Ok(Ok(_))), "unreaped child");
                if killed.is_err() {
                    eprintln!("child termination failed");
                }
                false
            }
        };
        drop(child);
        let passed = run.expect("parent controller");
        close_generation(hub, watch).await;
        assert!(
            passed && exited,
            "{race:?} reverse={reverse} protocol={passed} exit={exited}"
        );

        let (next, watch) = race_hub(&dir);
        invite.same_store(&next);
        let rx = watch_lock(&next);
        let end = if race == Race::Interrupt {
            End::Fenced
        } else {
            End::Empty
        };
        let h = next.clone();
        let deadline = RaceTime::now() + WAIT;
        let mut reopen =
            RaceTask::Running(tokio::spawn(async move { restore_after_update(&h).await }));
        let joined = matches!(timeout_at(deadline, reopen.join()).await, Ok(Ok(())))
            && RaceTime::now() < deadline;
        assert!(reopen.retired(&next).await, "unreaped reopen");
        let checked = std::panic::catch_unwind(AssertUnwindSafe(|| {
            assert!(joined, "reopen timeout or loss");
            assert!(finish_lock(&next, rx, invite.lock, None, end) == 0);
            invite.verdict(&next, end);
        }));
        close_generation(next, watch).await;
        if let Err(failure) = checked {
            std::panic::resume_unwind(failure);
        }
        // Teardown only, after both processes and the reopen have retired.
        // Do not depend on recursive removal clearing read-only attributes.
        invite.same_slot(&dir, (race == Race::Interrupt).then_some(CLAIMED_FILE));
        assert!(
            object(&state, INVITE).unwrap_or_else(|_| panic!("invitation read"))
                == Some((marker_id, bytes.clone())),
            "invitation changed"
        );
        let clean = |name, id, bytes: &[u8]| {
            let file = state.slot_file(name).ok().flatten().expect("cleanup file");
            assert!(
                file.test_id() == id
                    && file
                        .remove_seen(MAX_RESUME, &Sha256::digest(bytes).into(), || state.verify())
                        .is_ok(),
                "fixture cleanup"
            );
        };
        clean(INVITE, marker_id, &bytes);
        if race == Race::Interrupt {
            clean(
                CLAIMED_FILE,
                invite.original,
                &serde_json::to_vec(&pair(now).0).unwrap_or_else(|_| panic!("encode")),
            );
        }
        assert!(
            object(&state, INVITE)
                .unwrap_or_else(|_| panic!("invitation check"))
                .is_none()
        );
        invite.same_slot(&dir, None);
        // The fixture owner verifies the whole tree and checks removal after
        // the last handles (including Windows directory pins) have gone.
        drop((state, data));
        active.reaped();
        drop(root);
    }

    #[tokio::test]
    async fn portable_processes_have_one_winner() {
        if !race_child(RACE_SMOKE).await {
            race_round(RACE_SMOKE, Race::Smoke, false).await;
        }
    }

    #[tokio::test]
    async fn portable_processes_contend_on_claim_lock() {
        if race_child(RACE_LOCK).await {
            return;
        }
        for race in [Race::Release, Race::Exhaust, Race::Interrupt] {
            for reverse in [false, true] {
                race_round(RACE_LOCK, race, reverse).await;
            }
        }
    }

    #[tokio::test]
    async fn unissued_claim_does_not_quarantine() {
        let t = 1_760_000_000_000;
        for (a, r) in [(true, false), (true, true), (false, true)] {
            for (start, end) in [
                (t + RESUME_TTL_MS, t + RESUME_TTL_MS + 1),
                (t - MAX_FUTURE_SKEW_MS, t - MAX_FUTURE_SKEW_MS - 1),
            ] {
                let dir = temp_dir("unissued");
                let hub = receiver(&dir);
                let (resume, report) = pair(t);
                if a {
                    write_resume(&dir, &resume).unwrap();
                }
                if r {
                    write_result(&dir, &report).unwrap();
                }
                let parent = slot(attachments::state_dir(&dir)).unwrap();
                let before =
                    || [RESUME_FILE, RESULT_FILE].map(|name| object(&parent, name).unwrap());
                let original = before();
                hub.update.claim_step.set_now(start);
                at_step(
                    &hub,
                    if a {
                        Step::BeforeRename
                    } else {
                        Step::BeforeFeedback
                    },
                    || {
                        let recovery = lock(&hub.update.recovery).clone().unwrap();
                        assert!(!recovery.issued.load(Ordering::Acquire));
                        assert!(matches!(lock(&recovery.incoming).as_ref(),
                        Some(Incoming::Portable { resume, feedback })
                            if resume.is_some() == a && feedback.is_some() == r));
                        hub.update.claim_step.set_now(end);
                    },
                )
                .await;
                assert!(before() == original && calls(&hub, IoPoint::BeforeCall).is_empty());
                assert!(hub.update.status_for(true).error.as_deref() == Some(SLOT_ERROR));
                assert!(lock(&hub.update.recovery).is_none());
                assert!(!hub.update.quarantined.load(Ordering::Acquire));
                drop(hub.update.session_edit().unwrap());
                drop(hub.update.begin_handoff().unwrap());
                drop(hub.update.settle_edits().await);
                drop(parent);
                hub.store.close().unwrap();
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn first_issue_survives_later_refusal() {
        use SlotOp::*;
        for (step, expected) in [
            (Step::Io(Rename, IoPoint::BeforeCall), vec![]),
            (Step::BeforeFeedback, vec![Rename]),
            (Step::FeedbackRemoved, vec![Rename, Feedback]),
            (Step::Removed, vec![Rename, Feedback, Claimed]),
        ] {
            let dir = temp_dir("issued");
            let hub = receiver(&dir);
            let t = ref_proto::now_ms();
            let (resume, report) = pair(t);
            write_resume(&dir, &resume).unwrap();
            write_result(&dir, &report).unwrap();
            hub.update.claim_step.set_now(t + RESUME_TTL_MS);
            at_step(&hub, step, || {
                if expected.is_empty() {
                    let path = dir.join(CLAIMED_FILE);
                    std::fs::write(&path, b"occupied").unwrap();
                    assert!(std::fs::read(path).unwrap() == b"occupied");
                } else {
                    hub.update.claim_step.set_now(t + RESUME_TTL_MS + 1);
                }
            })
            .await;
            assert_eq!(calls(&hub, IoPoint::ReturnedOk), expected);
            let attempts = calls(&hub, IoPoint::BeforeCall);
            assert_eq!(
                attempts,
                if expected.is_empty() {
                    vec![Rename]
                } else {
                    expected.clone()
                }
            );
            assert_eq!(resume_path(&dir).exists(), expected.is_empty());
            assert_eq!(result_path(&dir).exists(), expected.len() < 2);
            assert_eq!(dir.join(CLAIMED_FILE).exists(), expected.len() < 3);
            assert!(hub.update.quarantined.load(Ordering::Acquire));
            assert!(
                lock(&hub.update.recovery)
                    .as_ref()
                    .unwrap()
                    .issued
                    .load(Ordering::Acquire)
            );
            restore_after_update(&hub).await;
            assert_eq!(calls(&hub, IoPoint::BeforeCall), attempts);
            assert!(hub.update.status_for(true).just_updated_from.is_none());
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn portable_pair_is_one_observation() {
        for step in [
            Step::Observed,
            Step::BeforeRename,
            Step::Renamed,
            Step::BeforeFeedback,
        ] {
            let renamed = matches!(step, Step::Renamed | Step::BeforeFeedback);
            for name in [RESUME_FILE, RESULT_FILE, CLAIMED_FILE] {
                if !renamed && name == CLAIMED_FILE {
                    continue;
                }
                let dir = temp_dir("pair");
                let hub = receiver(&dir);
                let (resume, result) = pair(ref_proto::now_ms());
                write_resume(&dir, &resume).unwrap();
                write_result(&dir, &result).unwrap();
                let path = dir.join(name);
                let source = if name == CLAIMED_FILE {
                    RESUME_FILE
                } else {
                    name
                };
                let parent = slot(attachments::state_dir(&dir)).unwrap();
                let original = object(&parent, source).unwrap().unwrap();
                let replacement = dir.join("replacement");
                std::fs::copy(dir.join(source), &replacement).unwrap();
                let copy = object(&parent, "replacement").unwrap().unwrap();
                assert!(copy.0 != original.0 && copy.1 == original.1);
                let absent = renamed && name == RESUME_FILE;
                let swap = at_step(&hub, step, || swap_observed(&path, &replacement, absent)).await;
                #[cfg(windows)]
                if swap == SwapEvidence::Denied {
                    assert_eq!(
                        calls(&hub, IoPoint::ReturnedOk),
                        [SlotOp::Rename, SlotOp::Feedback, SlotOp::Claimed]
                    );
                    assert!(object(&parent, "replacement").unwrap() == Some(copy));
                    drop(parent);
                    hub.store.close().unwrap();
                    std::fs::remove_dir_all(dir).unwrap();
                    continue;
                }
                assert_eq!(
                    swap,
                    if absent {
                        SwapEvidence::Reappeared
                    } else {
                        SwapEvidence::Replaced
                    }
                );
                assert!(object(&parent, name).unwrap() == Some(copy));
                assert!(
                    object(&parent, if absent { CLAIMED_FILE } else { "backup" }).unwrap()
                        == Some(original)
                );
                let expected = if renamed {
                    vec![SlotOp::Rename]
                } else {
                    vec![]
                };
                assert_eq!(calls(&hub, IoPoint::BeforeCall), expected);
                assert_eq!(calls(&hub, IoPoint::ReturnedOk), expected);
                drop(parent);
                let status = hub.update.status_for(true);
                assert!(status.error.as_deref() == Some(SLOT_ERROR));
                assert!(status.just_updated_from.is_none());
                hub.store.close().unwrap();
                std::fs::remove_dir_all(dir).unwrap();
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn portable_same_inode_still_requires_the_observed_bytes() {
        use std::io::Write;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        for name in [RESUME_FILE, RESULT_FILE] {
            let dir = temp_dir("rewrite");
            let hub = receiver(&dir);
            let (resume, result) = pair(ref_proto::now_ms());
            for (leaf, data) in [
                (RESUME_FILE, serde_json::to_vec(&resume).unwrap()),
                (RESULT_FILE, serde_json::to_vec(&result).unwrap()),
            ] {
                // Legacy private objects, not a permission change to a sealed file.
                let mut file = std::fs::File::options()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(dir.join(leaf))
                    .unwrap();
                file.write_all(&data).unwrap();
            }
            let path = dir.join(name);
            let identity = || {
                let m = path.metadata().unwrap();
                (m.dev(), m.ino())
            };
            let original = identity();
            let old = std::fs::read(&path).unwrap();
            at_step(&hub, Step::BeforeRename, || {
                std::fs::File::options()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(b" ")
                    .unwrap();
            })
            .await;
            let new = std::fs::read(&path).unwrap();
            let decoded =
                |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
            assert!(identity() == original && new != old && decoded(&new) == decoded(&old));
            assert!(calls(&hub, IoPoint::BeforeCall).is_empty());
            assert!(result_path(&dir).exists() && resume_path(&dir).exists());
            assert!(hub.update.status_for(true).error.as_deref() == Some(SLOT_ERROR));
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn single_file_consumers_do_not_split_a_pair() {
        let dir = temp_dir("adapters");
        let now = ref_proto::now_ms();
        let (resume, mut feedback) = pair(now);
        feedback.from_version = "other".into();
        write_resume(&dir, &resume).unwrap();
        write_result(&dir, &feedback).unwrap();
        assert!(consume_resume(&dir).is_none() && consume_result(&dir).is_none());
        let slot = PortableSlot::open(&dir, false).unwrap().unwrap();
        let snapshot = slot.snapshot().unwrap();
        assert!(
            snapshot
                .validate(now + RESUME_TTL_MS + 1, &slot.scope(), None)
                .is_err()
        );
        assert!(result_path(&dir).exists() && resume_path(&dir).exists());
        drop(slot);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn portable_missing_stays_missing() {
        for (initial_resume, initial_result) in [(false, false), (false, true), (true, false)] {
            let dir = temp_dir("late");
            let hub = receiver(&dir);
            let (resume, result) = pair(ref_proto::now_ms());
            let other = dir.join("late");
            write_resume(if initial_resume { &dir } else { &other }, &resume).unwrap();
            if initial_result || initial_resume {
                write_result(if initial_result { &dir } else { &other }, &result).unwrap();
            }
            let name = if initial_resume {
                RESULT_FILE
            } else {
                RESUME_FILE
            };
            let late = dir.join(name);
            let source = other.join(name);
            let swap = at_step(&hub, Step::Observed, || swap_observed(&late, &source, true)).await;
            assert_eq!(swap, SwapEvidence::Reappeared);
            assert!(late.is_file() && !source.exists());
            assert!(calls(&hub, IoPoint::BeforeCall).is_empty());
            assert!(resume_path(&dir).is_file());
            assert!(hub.update.status_for(true).just_updated_from.is_none());
            assert!(hub.update.status_for(true).error.as_deref() == Some(SLOT_ERROR));
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn expired_pair_frees_only_its_slot() {
        let dir = temp_dir("expired");
        let now = ref_proto::now_ms();
        let (resume, result) = pair(now - RESUME_TTL_MS - 1);
        write_resume(&dir, &resume).unwrap();
        write_result(&dir, &result).unwrap();
        let mut slot = PortableSlot::open(&dir, false).unwrap().unwrap();
        let snapshot = slot.snapshot().unwrap();
        snapshot.validate(now, &slot.scope(), None).unwrap();
        assert!(matches!(
            slot.consume_seen(snapshot, now, None, || now),
            Ok((None, None))
        ));
        drop(slot);
        write_resume(&dir, &pair(now).0).unwrap();
        assert!(consume_resume_at(&dir, now + RESUME_TTL_MS).is_some());
        write_resume(&dir, &pair(now + MAX_FUTURE_SKEW_MS + 1).0).unwrap();
        assert!(consume_resume_at(&dir, now).is_none() && resume_path(&dir).exists());
        assert!(consume_resume_at(&dir, now + 1).is_some());
        let (resume, _) = pair(now - RESUME_TTL_MS - 1);
        write_resume(&dir, &resume).unwrap();
        write_result(&dir, &pair(now).1).unwrap();
        let mut slot = PortableSlot::open(&dir, false).unwrap().unwrap();
        let snapshot = slot.snapshot().unwrap();
        snapshot.validate(now, &slot.scope(), None).unwrap();
        assert!(matches!(
            slot.consume_seen(snapshot, now, None, || now),
            Ok((None, Some(_)))
        ));
        drop(slot);
        write_resume(&dir, &pair(now).0).unwrap();
        let mut slot = PortableSlot::open(&dir, false).unwrap().unwrap();
        let snapshot = slot.snapshot().unwrap();
        snapshot.validate(now, &slot.scope(), None).unwrap();
        assert!(
            slot.consume_seen(snapshot, now, None, || now + RESUME_TTL_MS + 1)
                .is_err()
        );
        assert!(resume_path(&dir).exists());
        drop(slot);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pending_cleanup_needs_proven_nonpublication() {
        let dir = temp_dir("pending");
        let mut slot = PortableSlot::open(&dir, true).unwrap().unwrap();
        slot.step
            .arm(Step::Pending, || anyhow::bail!("before second publication"));
        assert!(slot.publish(&pair(ref_proto::now_ms()).0).is_err());
        assert!(dir.join(PENDING_FILE).exists());
        assert!(slot.discard().is_ok());
        drop(slot);
        assert!(!dir.join(PENDING_FILE).exists() && !resume_path(&dir).exists());

        // A real no-replace collision is already issued. Removing the
        // competing target afterwards does not turn it into Before.
        let mut slot = PortableSlot::open(&dir, true).unwrap().unwrap();
        let target = resume_path(&dir);
        slot.step.arm(Step::Pending, move || {
            std::fs::write(target, b"occupied")?;
            Ok(())
        });
        assert!(slot.publish(&pair(ref_proto::now_ms()).0).is_err());
        assert!(matches!(slot.published, Progress::Unknown));
        assert!(std::fs::read(resume_path(&dir)).unwrap() == b"occupied");
        std::fs::remove_file(resume_path(&dir)).unwrap();
        assert!(slot.discard().is_err());
        drop(slot);
        assert!(dir.join(PENDING_FILE).exists() && PortableSlot::open(&dir, false).is_err());
        std::fs::remove_dir_all(dir).unwrap();

        let dir = temp_dir("pending-replaced");
        let mut slot = PortableSlot::open(&dir, true).unwrap().unwrap();
        slot.step.arm(Step::Pending, || anyhow::bail!("not issued"));
        assert!(slot.publish(&pair(ref_proto::now_ms()).0).is_err());
        let pending = dir.join(PENDING_FILE);
        let original = dir.join("original");
        std::fs::rename(&pending, &original).unwrap();
        std::fs::copy(original, &pending).unwrap();
        assert!(slot.discard().is_err() && pending.exists());
        drop(slot);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn cancelled_waiter_cannot_orphan_claim() {
        for step in [
            Step::Observed,
            Step::BeforeRename,
            Step::Renamed,
            Step::Removed,
        ] {
            let dir = temp_dir("cancel");
            let hub = receiver(&dir);
            write_resume(&dir, &pair(ref_proto::now_ms()).0).unwrap();
            drop(restore_after_update(&hub));
            assert!(resume_path(&dir).exists());
            let (reached, ready) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            hub.update.claim_step.arm(step, move || {
                reached.send(()).unwrap();
                wait.recv_timeout(WAIT)?;
                Ok(())
            });
            let h = hub.clone();
            let mut task = tokio::spawn(async move { restore_after_update(&h).await });
            tokio::select! {
                r = ready => r.unwrap(),
                _ = &mut task => panic!("no claim"),
            }
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            assert!(hub.update.session_edit().is_err());
            restore_after_update(&hub).await;
            assert!(hub.update.is_busy());
            release.send(()).unwrap();
            drop(hub.update.settle_edits().await);
            assert!(hub.update.status_for(true).just_updated_from.as_deref() == Some("1"));
            assert!(!resume_path(&dir).exists() && !hub.update.is_busy());
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn denied_delete_handle_is_before_call() {
        for name in [RESUME_FILE, RESULT_FILE] {
            let dir = temp_dir("deny-delete");
            let hub = receiver(&dir);
            let (a, r) = pair(ref_proto::now_ms());
            let step = if name == RESUME_FILE {
                write_resume(&dir, &a).unwrap();
                Step::BeforeRename
            } else {
                write_result(&dir, &r).unwrap();
                Step::BeforeFeedback
            };
            let denied = File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(dir.join(name))
                .unwrap();
            at_step(&hub, step, || {
                let recovery = lock(&hub.update.recovery).clone().unwrap();
                assert!(
                    lock(&recovery.incoming).is_some() && !recovery.issued.load(Ordering::Acquire)
                );
            })
            .await;
            assert!(calls(&hub, IoPoint::BeforeCall).is_empty() && dir.join(name).exists());
            assert!(hub.update.status_for(true).error.as_deref() == Some(SLOT_ERROR));
            assert!(hub.update.session_edit().is_ok() && lock(&hub.update.recovery).is_none());
            drop(denied);
            restore_after_update(&hub).await;
            assert!(!dir.join(name).exists() && !calls(&hub, IoPoint::ReturnedOk).is_empty());
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn retained_feedback_is_not_delivery() {
        for (a, r, expired, step) in [
            (true, true, false, Step::FeedbackRemoved),
            (true, true, true, Step::Removed),
            (
                true,
                false,
                false,
                Step::Io(SlotOp::Claimed, IoPoint::AfterSync),
            ),
            (
                false,
                true,
                false,
                Step::Io(SlotOp::Feedback, IoPoint::BeforeSync),
            ),
            (false, true, true, Step::FeedbackRemoved),
        ] {
            let dir = temp_dir("retained");
            let hub = receiver(&dir);
            let now = ref_proto::now_ms();
            let (mut resume, mut report) = pair(now);
            report.error = "private failure\nsecond line".into();
            resume.sessions.push(SuspendedSession {
                id: "ses_keep".into(),
                kind: ResumeKind::None,
                queue: ["first", "second"]
                    .map(|text| user_message(MessageSource::Human, text.into(), vec![]))
                    .into(),
            });
            if a {
                write_resume(&dir, &resume).unwrap();
            }
            if r {
                write_result(&dir, &report).unwrap();
            }
            let body = a.then(|| serde_json::to_vec(&resume).unwrap());
            let error = r.then(|| serde_json::to_vec(&report).unwrap());
            drop((resume, report));
            hub.update.claim_step.set_now(if expired {
                now + RESUME_TTL_MS + 1
            } else {
                now
            });
            hub.update
                .claim_step
                .arm(step, || anyhow::bail!("injected post-call failure"));
            restore_after_update(&hub).await;
            assert!(lock(&hub.update.claim_step.0).is_none());
            assert!(!result_path(&dir).exists() && !resume_path(&dir).exists());
            let recovery = lock(&hub.update.recovery).clone().unwrap();
            assert!(recovery.issued.load(Ordering::Acquire));
            assert!(matches!(lock(&recovery.incoming).as_ref(),
                Some(Incoming::Portable { resume, feedback })
                    if resume.as_deref().map(|x| serde_json::to_vec(x).unwrap()) == body
                    && feedback.as_deref().map(|x| serde_json::to_vec(x).unwrap()) == error));
            let calls_before = calls(&hub, IoPoint::ReturnedOk);
            restore_after_update(&hub).await;
            assert_eq!(calls(&hub, IoPoint::ReturnedOk), calls_before);
            let status = hub.update.status_for(true);
            assert!(
                status.just_updated_from.is_none() && status.error.as_deref() == Some(SLOT_ERROR)
            );
            assert!(hub.update.session_edit().is_err());
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn claim_cleanup_failure_has_no_ticket() {
        let dir = temp_dir("cleanup");
        let hub = receiver(&dir);
        let (resume, result) = pair(ref_proto::now_ms());
        write_resume(&dir, &resume).unwrap();
        write_result(&dir, &result).unwrap();
        hub.update
            .claim_step
            .arm(Step::BeforeFeedback, || anyhow::bail!("cleanup refused"));
        restore_after_update(&hub).await;
        assert!(dir.join(CLAIMED_FILE).exists() && result_path(&dir).exists());
        assert!(hub.update.status_for(true).just_updated_from.is_none());
        assert!(hub.update.session_edit().is_err() && hub.update.is_busy());
        let recovery = lock(&hub.update.recovery).clone().unwrap();
        assert!(matches!(lock(&recovery.incoming).as_ref(),
            Some(Incoming::Portable { resume: Some(a), feedback: Some(r) })
                if a.updated_from == resume.updated_from && r.error == result.error));
        restore_after_update(&hub).await;
        assert!(dir.join(CLAIMED_FILE).exists() && result_path(&dir).exists());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn retire_worker_keeps_edit_until_reply() {
        let (dir, old, session, _) = queued_fixture();
        suspend_for_apply(&old, &dir, "1", "2", None)
            .unwrap()
            .commit();
        old.store.close().unwrap();
        drop(old);
        let hub = receiver(&dir);
        hub.insert_session(test_session(&session.id, "/", SessionStatus::Idle, vec![]));
        let (reached, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        hub.update.claim_step.arm(Step::Retiring, move || {
            reached.send(()).unwrap();
            wait.recv_timeout(WAIT)?;
            Ok(())
        });
        let h = hub.clone();
        let mut task = tokio::spawn(async move { restore_after_update(&h).await });
        tokio::select! {
            r = ready => r.unwrap(),
            _ = &mut task => panic!("no retirement"),
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let mut settle = std::pin::pin!(hub.update.settle_edits());
        let held = futures_util::poll!(&mut settle).is_pending();
        release.send(()).unwrap();
        assert!(held);
        drop(settle.await);
        crate::ops::shutdown_all(&hub).await;
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn shutdown_is_not_an_issue_witness() {
        for step in [Step::BeforeRename, Step::Renamed] {
            let dir = temp_dir("shutdown-claim");
            let hub = receiver(&dir);
            write_resume(&dir, &pair(ref_proto::now_ms()).0).unwrap();
            at_step(&hub, step, || hub.shutdown.cancel()).await;
            let issued = step == Step::Renamed;
            assert_eq!(hub.update.quarantined.load(Ordering::Acquire), issued);
            assert_eq!(lock(&hub.update.recovery).is_some(), issued);
            assert_eq!(dir.join(CLAIMED_FILE).exists(), issued);
            assert_eq!(resume_path(&dir).exists(), !issued);
            assert!(hub.shutdown.is_cancelled() && !hub.update.last_open_allowed());
            assert!(matches!(RestoreOwner::begin(&hub), Admission::Blocked));
            drop(
                tokio::time::timeout(WAIT, hub.update.settle_edits())
                    .await
                    .unwrap(),
            );
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[cfg(panic = "unwind")]
    #[tokio::test]
    async fn lost_worker_before_issue_is_still_unknown() {
        let dir = temp_dir("worker-lost");
        let hub = receiver(&dir);
        write_resume(&dir, &pair(ref_proto::now_ms()).0).unwrap();
        hub.update
            .claim_step
            .arm(Step::BeforeRename, || panic!("injected worker loss"));
        restore_after_update(&hub).await;
        let recovery = lock(&hub.update.recovery).clone().unwrap();
        assert!(lock(&recovery.incoming).is_some() && !recovery.issued.load(Ordering::Acquire));
        assert!(
            hub.update.quarantined.load(Ordering::Acquire) && hub.update.session_edit().is_err()
        );
        restore_after_update(&hub).await;
        assert!(resume_path(&dir).exists() && calls(&hub, IoPoint::BeforeCall).is_empty());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn lost_feedback_reply_is_not_replayed() {
        let dir = temp_dir("lost-report");
        let hub = receiver(&dir);
        let mut report = pair(ref_proto::now_ms()).1;
        report.error = "private failure\nsecond line".into();
        let expected = serde_json::to_vec(&report).unwrap();
        write_result(&dir, &report).unwrap();
        drop(report);
        let (reached, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        hub.update.claim_step.arm(Step::FeedbackRemoved, move || {
            reached.send(()).unwrap();
            wait.recv_timeout(WAIT)?;
            Ok(())
        });
        let Admission::Owner(owner) = RestoreOwner::begin(&hub) else {
            panic!("not admitted")
        };
        let task = tokio::spawn(restore_owned(owner));
        tokio::time::timeout(WAIT, ready).await.unwrap().unwrap();
        task.abort();
        assert!(matches!(task.await, Err(e) if e.is_cancelled()));
        assert!(hub.update.session_edit().is_err() && !result_path(&dir).exists());
        release.send(()).unwrap();
        drop(
            tokio::time::timeout(WAIT, hub.update.settle_edits())
                .await
                .unwrap(),
        );
        let recovery = lock(&hub.update.recovery).clone().unwrap();
        assert!(matches!(lock(&recovery.incoming).as_ref(),
            Some(Incoming::Portable { resume: None, feedback: Some(r) })
                if serde_json::to_vec(r.as_ref()).unwrap() == expected));
        restore_after_update(&hub).await;
        assert_eq!(calls(&hub, IoPoint::ReturnedOk), [SlotOp::Feedback]);
        assert!(hub.update.status_for(true).error.as_deref() == Some(SLOT_ERROR));
        assert!(!hub.update.last_open_allowed() && hub.update.session_edit().is_err());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn store_closed_before_retirement_cannot_complete_claim() {
        let (dir, old, _, _) = queued_fixture();
        suspend_for_apply(&old, &dir, "1", "2", None)
            .unwrap()
            .commit();
        old.store.close().unwrap();
        drop(old);
        let hub = receiver(&dir);
        let Admission::Owner(owner) = RestoreOwner::begin(&hub) else {
            panic!("not admitted")
        };
        let mut slot = PortableSlot::open(&dir, false).unwrap().unwrap();
        let claim = slot
            .claim(ref_proto::now_ms(), Some(&hub.store), &owner)
            .unwrap()
            .0
            .unwrap();
        drop(slot);
        hub.store.close().unwrap();
        let result = retire_owned(&owner, claim).await;
        owner.finish(result.is_ok());
        drop(owner);
        assert!(result.is_err() && hub.update.session_edit().is_err());
        assert!(lock(&hub.update.recovery).is_some());
        assert_eq!(
            dir.join("data/attachments/.handoff")
                .read_dir()
                .unwrap()
                .count(),
            1
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn lost_owner_keeps_body_without_a_second_claim() {
        let dir = temp_dir("lost-owner");
        let hub = receiver(&dir);
        let resume = pair(ref_proto::now_ms()).0;
        write_resume(&dir, &resume).unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        hub.update.claim_step.arm(Step::Removed, move || {
            tx.send(()).unwrap();
            wait.recv_timeout(WAIT)?;
            Ok(())
        });
        let Admission::Owner(owner) = RestoreOwner::begin(&hub) else {
            panic!("not admitted")
        };
        let mut task = tokio::spawn(restore_owned(owner));
        tokio::select! {
            r = rx => r.unwrap(),
            _ = &mut task => panic!("no removal"),
        }
        task.abort();
        assert!(matches!(task.await, Err(e) if e.is_cancelled()));
        assert!(hub.update.begin_handoff().is_err());
        release.send(()).unwrap();
        drop(hub.update.settle_edits().await);
        let recovery = lock(&hub.update.recovery).clone().unwrap();
        assert!(matches!(lock(&recovery.incoming).as_ref(),
            Some(Incoming::Portable { resume: Some(a), feedback: None })
                if a.created_at_ms == resume.created_at_ms));
        assert!(hub.update.session_edit().is_err() && !resume_path(&dir).exists());
        assert!(hub.update.status_for(true).just_updated_from.is_none());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn cancelled_receiver_cannot_release_edit_inside_retirement() {
        let (dir, old, session, msg) = queued_fixture();
        suspend_for_apply(&old, &dir, "1", "2", None)
            .unwrap()
            .commit();
        old.store.close().unwrap();
        drop(old);
        let hub = receiver(&dir);
        session.lock().messages.push(msg);
        hub.store.save(session.persisted());
        hub.store.flush().unwrap();
        let Admission::Owner(owner) = RestoreOwner::begin(&hub) else {
            panic!("not admitted")
        };
        let mut slot = PortableSlot::open(&dir, false).unwrap().unwrap();
        slot.step = hub.update.claim_step.clone();
        let claim = slot
            .claim(ref_proto::now_ms(), Some(&hub.store), &owner)
            .unwrap()
            .0
            .unwrap();
        drop(slot);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        hub.update.claim_step.arm(Step::Immediate, move || {
            tx.send(()).unwrap();
            wait.recv_timeout(WAIT)?;
            Ok(())
        });
        let mut task = tokio::spawn(async move { retire_owned(&owner, claim).await });
        tokio::select! {
            r = rx => r.unwrap(),
            _ = &mut task => panic!("no retirement transaction"),
        }
        task.abort();
        assert!(matches!(task.await, Err(e) if e.is_cancelled()));
        let mut settle = std::pin::pin!(hub.update.settle_edits());
        let held = futures_util::poll!(&mut settle).is_pending();
        release.send(()).unwrap();
        assert!(held);
        drop(settle.await);
        assert!(hub.update.is_busy() && hub.update.session_edit().is_err());
        assert_eq!(
            dir.join("data/attachments/.handoff")
                .read_dir()
                .unwrap()
                .count(),
            0
        );
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn pending_only_publish_failure_rolls_back_with_its_slot() {
        let (dir, hub, session, msg) = queued_fixture();
        hub.update
            .claim_step
            .arm(Step::Pending, || anyhow::bail!("second write not issued"));
        assert!(suspend_for_apply(&hub, &dir, "1", "2", None).is_err());
        assert!(hub.update.claim_step.0.lock().unwrap().is_none());
        assert!(!dir.join(PENDING_FILE).exists() && !resume_path(&dir).exists());
        assert!(session.lock().queue.front().is_some_and(|q| q.id == msg.id));
        assert_eq!(
            dir.join("data/attachments/.handoff")
                .read_dir()
                .unwrap()
                .count(),
            1
        );
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn only_the_restore_owner_may_release_startup() {
        for preset in [false, true] {
            let dir = temp_dir("startup");
            let hub = receiver(&dir);
            write_resume(&dir, &pair(ref_proto::now_ms()).0).unwrap();
            let edit = hub.update.session_edit().unwrap();
            lock(&hub.update.state).restoring = preset;
            let watch = hub.update.subscribe_status();
            restore_after_update(&hub).await;
            assert!(hub.update.is_busy() && resume_path(&dir).exists());
            assert_eq!(lock(&hub.update.state).restoring, preset);
            assert_eq!(hub.update.session_edit().is_err(), preset);
            drop(edit);
            assert!(lock(&hub.update.recovery).is_none() && !hub.update.last_open_allowed());
            assert!(calls(&hub, IoPoint::BeforeCall).is_empty());
            for status in [
                hub.update.status_for(true),
                hub.update.status_for(false),
                watch.borrow().clone(),
                hub.update.subscribe_status().borrow().clone(),
            ] {
                assert_eq!(status.phase, UpdatePhase::Error);
                assert!(status.error.as_deref() == Some(SLOT_ERROR));
                assert!(
                    !status.can_apply_update
                        && status.cannot_apply_reason.as_deref() == Some(SLOT_ERROR)
                );
            }
            // Explicit library retry only; releasing a reader never starts one.
            restore_after_update(&hub).await;
            assert!(hub.update.last_open_allowed() && !resume_path(&dir).exists());
            assert!(lock(&hub.update.recovery).is_none() && !hub.update.is_busy());
            assert!(hub.update.status_for(true).just_updated_from.as_deref() == Some("1"));
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn admission_loser_cannot_overwrite_owner() {
        let dir = temp_dir("loser");
        let hub = receiver(&dir);
        let (a, r) = pair(ref_proto::now_ms());
        write_resume(&dir, &a).unwrap();
        write_result(&dir, &r).unwrap();
        let stale = lock(&hub.update.state).restore_epoch.clone();
        let read = hub.update.session_edit().unwrap();
        let failed = hub.update.begin_handoff().ok();
        assert!(failed.is_none());
        drop(read);
        let Admission::Owner(owner) = RestoreOwner::begin(&hub) else {
            panic!("not admitted")
        };
        restore_after_update(&hub).await;
        assert!(owner.check().is_ok() && resume_path(&dir).exists());
        assert!(lock(&hub.update.state).restore_notice.is_none());
        restore_owned(owner.clone()).await.unwrap();
        owner.finish(true);
        assert!(matches!(RestoreOwner::begin(&hub), Admission::Other));
        drop(owner);
        assert!(matches!(
            RestoreOwner::admit(&hub, stale, failed),
            Admission::Other
        ));
        assert!(hub.update.last_open_allowed() && lock(&hub.update.recovery).is_none());
        assert!(hub.update.status_for(true).error.as_deref() == Some(r.error.as_str()));
        assert_eq!(
            calls(&hub, IoPoint::ReturnedOk),
            [SlotOp::Rename, SlotOp::Feedback, SlotOp::Claimed]
        );
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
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
            goal_context: None,
        };
        let resume = UpdateResume {
            created_at_ms: now,
            updated_from: "0.2.6".into(),
            updated_to: "0.2.7".into(),
            sessions: vec![SuspendedSession {
                id: "ses_abc".into(),
                queue: vec![msg],
                kind: ResumeKind::Continue,
            }],
            pending_update_tool: None,
        };
        write_resume(&dir, &resume).unwrap();
        assert!(resume_path(&dir).exists());

        // Consuming once returns the payload and deletes the file.
        let loaded = consume_resume_at(&dir, now + 5_000).unwrap();
        assert_eq!(loaded.updated_from, "0.2.6");
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].queue.len(), 1);
        assert_eq!(loaded.sessions[0].kind, ResumeKind::Continue);
        assert!(!resume_path(&dir).exists());
        assert!(consume_resume_at(&dir, now + 5_000).is_none());

        // Expired resume file is deleted and ignored.
        write_resume(&dir, &resume).unwrap();
        assert!(consume_resume_at(&dir, now + RESUME_TTL_MS + 1).is_none());
        assert!(!resume_path(&dir).exists());

        let _ = std::fs::remove_dir_all(dir);
    }

    fn legacy_payload(now: i64) -> serde_json::Value {
        json!({
            "created_at_ms": now, "updated_from": "1", "updated_to": ref_proto::APP_VERSION,
            "sessions": [{"id":"ses_a", "queue":[{
                "id":"msg_a", "role":"user", "time":1, "goal_context":null,
                "parts":[{"type":"text", "text":"q"}]
            }]}]
        })
    }

    fn legacy_picture(mask: u8) -> serde_json::Value {
        let pic = attachments::tests::picture();
        let mut image = json!({"mime":pic.mime, "data":pic.data});
        if mask & 1 != 0 {
            image["id"] = json!(null);
        }
        if mask & 2 != 0 {
            image["size"] = json!(null);
        }
        image
    }

    fn publish_raw(dir: &Path, name: &str, raw: &serde_json::Value) {
        let parent = slot(attachments::state_dir(dir)).unwrap();
        slot(parent.publish(name, &serde_json::to_vec(raw).unwrap(), || Ok(()))).unwrap();
    }

    #[tokio::test]
    async fn legacy_nulls_only_at_typed_inline_paths() {
        let dir = temp_dir("legacy-nulls");
        let now = ref_proto::now_ms();
        for explicit in [false, true] {
            let mut raw = legacy_payload(now);
            if explicit {
                raw["pending_update_tool"] = json!(null);
            }
            publish_raw(&dir, RESUME_FILE, &raw);
            let a = consume_resume(&dir).unwrap();
            assert!(a.pending_update_tool.is_none() && a.sessions[0].kind == ResumeKind::None);
            assert!(a.sessions[0].queue[0].goal_context.is_none());
            for mask in 0..4 {
                let mut image = legacy_picture(mask);
                image["type"] = json!("image");
                let m = &mut raw["sessions"][0]["queue"][0];
                m["parts"] = json!([image]);
                m["goal_context"] = json!({"text":"goal", "images":[legacy_picture(mask)]});
                publish_raw(&dir, RESUME_FILE, &raw);
                let a = consume_resume(&dir).unwrap();
                let m = &a.sessions[0].queue[0];
                assert!(matches!(&m.parts[0], Part::Image { image, .. } if inline(image)));
                assert!(inline(&m.goal_context.as_ref().unwrap().images[0]));
                assert!(!resume_path(&dir).exists());
            }
        }
        std::fs::remove_dir_all(dir).unwrap();

        for case in [
            "unknown",
            "text",
            "wrong-layer",
            "goal",
            "data",
            "partial",
            "future",
            "tool",
            "empty-vec",
        ] {
            let dir = temp_dir("legacy-denied");
            let mut raw = legacy_payload(now);
            let m = &mut raw["sessions"][0]["queue"][0];
            match case {
                "unknown" => m["future_ref"] = json!(null),
                "text" => m["parts"][0]["id"] = json!(null),
                "wrong-layer" => m["size"] = json!(null),
                "goal" => m["goal_context"] = json!({"text":"goal", "id":null}),
                "empty-vec" => m["goal_context"] = json!({"text":"goal", "images":[]}),
                "tool" => {
                    raw["pending_update_tool"] = json!({
                        "session_id":"ses_a", "message_id":"msg_tool", "call_id":"call", "part_index":0,
                        "from_version":"1", "to_version":ref_proto::APP_VERSION,
                    })
                }
                _ => {
                    let mut image = legacy_picture(3);
                    image["type"] = json!("image");
                    match case {
                        "data" => image["data"] = json!(""),
                        "partial" => image["id"] = json!("opaque"),
                        _ => image["future_ref"] = json!(null),
                    }
                    m["parts"] = json!([image]);
                }
            }
            publish_raw(&dir, RESUME_FILE, &raw);
            assert!(consume_resume_at(&dir, now).is_none());
            assert!(consume_resume_at(&dir, now + RESUME_TTL_MS + 1).is_none());
            assert!(std::fs::read(resume_path(&dir)).unwrap() == serde_json::to_vec(&raw).unwrap());
            std::fs::remove_dir_all(dir).unwrap();
        }

        let dir = temp_dir("strict-result");
        let mut result = serde_json::to_value(pair(now).1).unwrap();
        result["goal_context"] = json!(null);
        publish_raw(&dir, RESULT_FILE, &result);
        assert!(consume_result_at(&dir, now).is_none() && result_path(&dir).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn expired_legacy_nulls_use_production_claim() {
        for (expired, with_error) in [(false, false), (false, true), (true, true)] {
            let dir = temp_dir("legacy-store");
            let now = ref_proto::now_ms();
            let mut opts = crate::HubOptions::new(dir.join("data"));
            opts.is_mock = true;
            opts.home = None;
            opts.config_loader = Arc::new(|_| Config::default());
            opts.state_dir = Some(dir.clone());
            let hub = Hub::new(opts);
            let s = test_session(
                "ses_a",
                &dir.to_string_lossy(),
                SessionStatus::Idle,
                vec![user_message(MessageSource::Human, "history".into(), vec![])],
            );
            hub.store.save(s.persisted());
            hub.store.flush().unwrap();
            assert!(hub.store.load(&s.id).is_ok() && hub.session(&s.id).is_none());
            let mut raw = legacy_payload(now);
            let mut image = legacy_picture(3);
            image["type"] = json!("image");
            raw["sessions"][0]["queue"][0]["parts"]
                .as_array_mut()
                .unwrap()
                .push(image);
            publish_raw(&dir, RESUME_FILE, &raw);
            if with_error {
                write_result(&dir, &pair(now).1).unwrap();
            }
            hub.update.claim_step.set_now(if expired {
                now + RESUME_TTL_MS + 1
            } else {
                now
            });
            restore_after_update(&hub).await;
            let status = hub.update.status_for(true);
            assert!(hub.update.last_open_allowed() && lock(&hub.update.recovery).is_none());
            assert_eq!(status.just_updated_from.is_some(), !expired && !with_error);
            assert!(status.error.as_deref() == (!expired && with_error).then_some("failed"));
            assert!(
                !result_path(&dir).exists()
                    && !resume_path(&dir).exists()
                    && !dir.join(CLAIMED_FILE).exists()
            );
            if expired {
                assert!(hub.session(&s.id).is_none());
                write_resume(&dir, &pair(now).0).unwrap();
                assert!(consume_resume_at(&dir, now).is_some());
            } else {
                let loaded = hub.session(&s.id).unwrap();
                let st = loaded.lock();
                assert!(
                    st.messages
                        .iter()
                        .chain(st.queue.iter())
                        .any(|m| m.id == "msg_a")
                );
            }
            crate::ops::shutdown_all(&hub).await;
            hub.store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn legacy_nulls_do_not_extend_to_pinned_handoffs() {
        let dir = temp_dir("mixed-legacy");
        let hub = receiver(&dir);
        let t = ref_proto::now_ms();
        let mut raw = legacy_payload(t);
        let stub = hub
            .store
            .attachments()
            .unwrap()
            .publish(attachments::tests::picture())
            .unwrap();
        let mut image = serde_json::to_value(&stub).unwrap();
        image["type"] = json!("image");
        raw["sessions"][0]["queue"][0]["parts"]
            .as_array_mut()
            .unwrap()
            .push(image);
        let typed: UpdateResume = serde_json::from_value(raw.clone()).unwrap();
        let scope = Scope::open(&dir, None).unwrap();
        attachments::pin_handoff(&hub.store, &typed, &scope).unwrap();
        publish_raw(&dir, RESUME_FILE, &raw);
        restore_after_update(&hub).await;
        assert!(calls(&hub, IoPoint::BeforeCall).is_empty() && !hub.update.last_open_allowed());
        assert!(resume_path(&dir).exists() && lock(&hub.update.recovery).is_none());
        attachments::verify_handoff(&hub.store, &typed, &scope).unwrap();

        // Same logical payload and manifest, now with canonical fields.
        std::fs::rename(resume_path(&dir), dir.join("legacy")).unwrap();
        publish_raw(&dir, RESUME_FILE, &serde_json::to_value(&typed).unwrap());
        hub.update.claim_step.set_now(t + RESUME_TTL_MS);
        at_step(&hub, Step::BeforeRename, || {
            hub.update.claim_step.set_now(t + RESUME_TTL_MS + 1)
        })
        .await;
        assert!(hub.update.session_edit().is_ok() && calls(&hub, IoPoint::BeforeCall).is_empty());
        attachments::verify_handoff(&hub.store, &typed, &scope).unwrap();
        assert!(claim_portable(&dir, t, Some(&hub.store)).unwrap().is_some());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn legacy_normalization_does_not_replace_the_digest() {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let dir = temp_dir("legacy-bytes");
        let hub = receiver(&dir);
        let path = resume_path(&dir);
        let mut file = std::fs::File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        let bytes = serde_json::to_vec(&legacy_payload(ref_proto::now_ms())).unwrap();
        file.write_all(&bytes).unwrap();
        at_step(&hub, Step::BeforeRename, || file.write_all(b" ").unwrap()).await;
        drop(file);
        assert!(std::fs::read(path).unwrap() == [bytes.as_slice(), b" "].concat());
        assert!(calls(&hub, IoPoint::BeforeCall).is_empty() && !hub.update.last_open_allowed());
        assert!(hub.update.session_edit().is_ok());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resume_kind_and_pending_tool_serde_and_legacy_compat() {
        let pt = PendingUpdateTool {
            session_id: "ses_upd".into(),
            message_id: "msg_upd".into(),
            call_id: "call_1".into(),
            part_index: 2,
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
        };
        let resume = UpdateResume {
            created_at_ms: 1_760_000_000_000,
            updated_from: "0.2.6".into(),
            updated_to: "0.2.7".into(),
            sessions: vec![
                SuspendedSession {
                    id: "ses_none".into(),
                    queue: vec![],
                    kind: ResumeKind::None,
                },
                SuspendedSession {
                    id: "ses_cont".into(),
                    queue: vec![],
                    kind: ResumeKind::Continue,
                },
                SuspendedSession {
                    id: "ses_rep".into(),
                    queue: vec![],
                    kind: ResumeKind::Reprompt {
                        wait_kind: "permission".into(),
                        detail: "bash".into(),
                    },
                },
            ],
            pending_update_tool: Some(pt.clone()),
        };
        let raw = serde_json::to_string(&resume).unwrap();
        let decoded: UpdateResume = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded.sessions[0].kind, ResumeKind::None);
        assert_eq!(decoded.sessions[1].kind, ResumeKind::Continue);
        assert_eq!(
            decoded.sessions[2].kind,
            ResumeKind::Reprompt {
                wait_kind: "permission".into(),
                detail: "bash".into(),
            }
        );
        assert_eq!(decoded.pending_update_tool, Some(pt));

        // Legacy JSON without `kind` or `pending_update_tool` deserializes with defaults.
        let legacy = r#"{
            "created_at_ms": 1760000000000,
            "updated_from": "0.2.5",
            "updated_to": "0.2.6",
            "sessions": [{ "id": "ses_legacy", "queue": [] }]
        }"#;
        let parsed: UpdateResume = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.sessions.len(), 1);
        assert_eq!(parsed.sessions[0].kind, ResumeKind::None);
        assert_eq!(parsed.pending_update_tool, None);
    }

    #[tokio::test]
    async fn failed_handoff_preserves_arrivals_without_duplicate_delivery() {
        let dir = temp_dir("handoff-queue");
        let hub = Hub::new(crate::HubOptions::new(dir.join("data")));
        let s = test_session("ses_queue", "/", SessionStatus::Idle, vec![]);
        hub.insert_session(s.clone());
        let make = |text: &str| user_message(MessageSource::Human, text.into(), vec![]);
        let delivered = make("delivered");
        s.lock().queue.extend([delivered.clone(), make("held")]);
        let scope = Scope::open(&dir, None).unwrap();
        let result = suspend_with(&hub, &scope, "1", "2", None, |_| {
            {
                let mut st = s.lock();
                st.messages.push(delivered);
                st.queue.push_back(make("later"));
            }
            crate::ops::persist(&hub, &s);
            anyhow::bail!("simulated publication failure")
        });
        assert!(result.is_err());
        let saved = hub.store.load(&s.id).unwrap();
        let order: Vec<_> = saved.messages.iter().map(Message::raw_text).collect();
        assert_eq!(order, ["delivered", "held", "later"]);
        assert_eq!(s.lock().queue.len(), 2);
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn queued_fixture() -> (PathBuf, Arc<Hub>, Arc<Session>, Message) {
        let dir = temp_dir("pins");
        let hub = Hub::new(crate::HubOptions::new(dir.join("data")));
        let s = test_session("ses_pins", "/", SessionStatus::Idle, vec![]);
        hub.insert_session(s.clone());
        let image = hub
            .store
            .attachments()
            .unwrap()
            .publish(attachments::tests::picture())
            .unwrap();
        let msg = user_message(MessageSource::Human, "queued".into(), vec![image]);
        s.lock().queue.push_back(msg.clone());
        (dir, hub, s, msg)
    }

    #[tokio::test]
    async fn handoff_pins_until_persisted() {
        use crate::attachments::{Key, retire_handoff};
        for case in 0..3 {
            let (dir, hub, s, msg) = queued_fixture();
            let data = dir.join("data");
            let handoff = data.join("attachments/.handoff");
            let key = Key::parse(&msg.prompt_images()[0].image).unwrap().unwrap();
            let scope = Scope::open(&dir, None).unwrap();
            let failed = suspend_with(&hub, &scope, "1", "2", None, |_| {
                assert_eq!(handoff.read_dir()?.count(), 1);
                anyhow::bail!("simulated uncertain publication")
            });
            assert!(failed.is_err());
            assert_eq!(s.lock().queue.front().unwrap().id, msg.id);
            assert!(hub.store.load_message(&s.id, &msg.id).unwrap().is_some());
            suspend_for_apply(&hub, &dir, "1", "3", None)
                .unwrap()
                .commit();
            crate::ops::persist(&hub, &s);
            assert!(hub.store.load_message(&s.id, &msg.id).unwrap().is_none());
            assert_eq!(handoff.read_dir().unwrap().count(), 2);
            hub.store.close().unwrap();
            let store = Store::new(data);
            assert!(store.attachments().unwrap().read(&key).is_ok());
            let ticket = claim_portable(&dir, ref_proto::now_ms(), Some(&store))
                .unwrap()
                .unwrap();
            assert!(
                claim_portable(&dir, ref_proto::now_ms(), Some(&store))
                    .unwrap()
                    .is_none()
            );
            if case > 0 {
                let mut saved = msg;
                if case == 1 {
                    saved.parts.pop();
                }
                s.lock().messages.push(saved);
                store.save(s.persisted());
            }
            assert_eq!(retire_handoff(&store, ticket).is_ok(), case == 2);
            assert_eq!(
                handoff.read_dir().unwrap().count(),
                if case == 2 { 1 } else { 2 }
            );
            store.close().unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn portable_claim_failure_preserves_pin() {
        let (dir, hub, s, _) = queued_fixture();
        let held = suspend_for_apply(&hub, &dir, "1", "2", None).unwrap();
        assert!(dir.join(PENDING_FILE).exists());
        held.rollback().unwrap();
        assert_eq!(s.lock().queue.len(), 1);
        assert!(!resume_path(&dir).exists() && !dir.join(PENDING_FILE).exists());
        suspend_for_apply(&hub, &dir, "1", "3", None)
            .unwrap()
            .commit();
        let claimed = dir.join(CLAIMED_FILE);
        std::fs::write(&claimed, b"occupied").unwrap();
        for _ in 0..2 {
            assert!(claim_portable(&dir, ref_proto::now_ms(), Some(&hub.store)).is_err());
        }
        assert!(resume_path(&dir).exists());
        assert_eq!(
            dir.join("data/attachments/.handoff")
                .read_dir()
                .unwrap()
                .count(),
            2
        );
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn handoff_receipt_is_store_scoped() {
        let (dir, hub, _, _) = queued_fixture();
        let other = Store::new(dir.join("other"));
        let resume = suspend_for_apply(&hub, &dir, "1", "2", None)
            .unwrap()
            .commit();
        let now = resume.created_at_ms;
        assert!(claim_portable(&dir, now + RESUME_TTL_MS + 1, Some(&hub.store)).is_err());
        assert!(resume_path(&dir).exists());
        assert!(claim_portable(&dir, now, Some(&other)).is_err());
        assert!(consume_resume_at(&dir, now).is_none());
        let second = dir.join("second");
        let mut slot = PortableSlot::open(&second, true).unwrap().unwrap();
        slot.publish(&resume).unwrap();
        slot.grant().unwrap();
        drop(slot);
        assert!(claim_portable(&second, now, Some(&hub.store)).is_err());
        assert!(
            claim_portable(&dir, now, Some(&hub.store))
                .unwrap()
                .is_some()
        );
        assert!(
            claim_portable(&dir, now, Some(&hub.store))
                .unwrap()
                .is_none()
        );
        other.close().unwrap();
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn failed_pin_keeps_idle_attachment_queue() {
        use ref_proto::Request;
        let (dir, hub, s, msg) = queued_fixture();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("data/.attachments-write.lock"))
            .unwrap();
        lock.lock().unwrap();
        assert!(suspend_for_apply(&hub, &dir, "1", "2", None).is_err());
        drop(lock);
        assert!(s.lock().run.is_none());
        assert_eq!(s.lock().queue.len(), 1);
        assert!(hub.store.load_message(&s.id, &msg.id).unwrap().is_some());
        let conn = hub.add_conn();
        conn.lock().hello = true;
        let undo = Request::Undo {
            session_id: s.id.clone(),
            message_id: None,
        };
        assert!(crate::api::handle(&hub, &conn, undo).await.is_err());
        let remove = Request::RemoveQueued {
            session_id: s.id.clone(),
            message_id: msg.id.clone(),
        };
        let reply = crate::api::handle(&hub, &conn, remove).await.unwrap();
        assert!(reply["removed"] == true && reply["images"].as_array().unwrap().len() == 1);
        assert!(s.lock().queue.is_empty());
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn close_cannot_overtake_handoff() {
        use ref_proto::Request;
        let (dir, hub, s, msg) = queued_fixture();
        let held = suspend_for_apply(&hub, &dir, "1", "2", None).unwrap();
        let conn = hub.add_conn();
        conn.lock().hello = true;
        let close = Request::Close {
            session_id: s.id.clone(),
        };
        let delete = Request::Delete {
            session_id: s.id.clone(),
        };
        for request in [close, delete] {
            assert!(crate::api::handle(&hub, &conn, request).await.is_err());
        }
        assert!(crate::stash::stash_all(&hub, None).await.is_err());
        crate::ops::persist(&hub, &s);
        assert!(hub.store.load_message(&s.id, &msg.id).unwrap().is_some());
        held.rollback().unwrap();
        assert!(Arc::ptr_eq(&s, &hub.session(&s.id).unwrap()));
        assert_eq!(s.lock().queue.len(), 1);
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn finished_run_resumes_queue_once() {
        let (dir, hub, s, msg) = queued_fixture();
        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::engine::start_custom_run(&hub, &s, move |_, _, _| async move {
            rx.await.unwrap();
        })
        .unwrap();
        let first = s.lock().last_run_id.unwrap();
        let held = suspend_for_apply(&hub, &dir, "1", "2", None).unwrap();
        tx.send(()).unwrap();
        assert!(crate::engine::wait_idle(&s, std::time::Duration::from_secs(5)).await);
        assert!(hub.store.load_message(&s.id, &msg.id).unwrap().is_some());
        held.rollback().unwrap();
        assert_ne!(s.lock().last_run_id, Some(first));
        assert!(s.lock().run.is_some());
        assert_eq!(s.lock().queue.len(), 1);
        crate::ops::shutdown_all(&hub).await;
        hub.store.close().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn suspend_live_sessions_infers_kinds_and_deduplicates_pending_tool() {
        let dir = temp_dir("suspend-kinds");
        let state_dir = dir.join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(state_dir.clone());
        let hub = Hub::new(opts);

        let cwd = dir.to_string_lossy().to_string();
        let s_idle = test_session("ses_idle", &cwd, SessionStatus::Idle, vec![]);
        let s_busy = test_session("ses_busy", &cwd, SessionStatus::Busy, vec![]);
        let s_perm = test_session("ses_perm", &cwd, SessionStatus::WaitingPermission, vec![]);
        s_perm.lock().perms.push(PendingPerm {
            request: PermissionRequest {
                session_id: "ses_perm".into(),
                message_id: "msg_p".into(),
                call_id: "call_p".into(),
                tool: "bash".into(),
                purpose: "run tests".into(),
                input: json!({}),
                time: 0,
                preview: None,
            },
            tx: None,
        });
        let s_q = test_session("ses_q", &cwd, SessionStatus::WaitingQuestion, vec![]);
        s_q.lock().questions.push(PendingQuestion {
            request: QuestionRequest {
                session_id: "ses_q".into(),
                message_id: "msg_q".into(),
                call_id: "call_q".into(),
                questions: vec![Question {
                    question: "Which target?".into(),
                    header: "Target".into(),
                    options: vec![],
                    multiple: false,
                    custom: true,
                }],
                time: 0,
            },
            tx: None,
        });
        let mut running = user_message(MessageSource::Human, String::new(), vec![]);
        running.role = Role::Assistant;
        running.id = "msg_u".into();
        running.parts = vec![Part::Tool {
            call_id: "call_u".into(),
            name: "ref_update".into(),
            purpose: "apply".into(),
            input: json!({"action":"apply"}),
            raw_input: r#"{"action":"apply"}"#.into(),
            state: ToolState::Running,
            output: None,
            meta: None,
            images: vec![],
            time: 1,
            time_end: None,
            run_at: None,
            provider_data: None,
        }];
        let s_updater = test_session("ses_updater", &cwd, SessionStatus::Running, vec![running]);

        for s in [&s_idle, &s_busy, &s_perm, &s_q, &s_updater] {
            hub.insert_session(s.clone());
        }

        let pt = PendingUpdateTool {
            session_id: "ses_updater".into(),
            message_id: "msg_u".into(),
            call_id: "call_u".into(),
            part_index: 0,
            from_version: "0.2.6".into(),
            to_version: "0.2.7".into(),
        };
        let suspended = suspend_for_apply(&hub, &state_dir, "0.2.6", "0.2.7", Some(pt.clone()))
            .unwrap()
            .commit();
        assert_eq!(suspended.pending_update_tool, Some(pt));

        let kind_of = |id: &str| {
            suspended
                .sessions
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.kind.clone())
                .unwrap()
        };
        assert_eq!(kind_of("ses_idle"), ResumeKind::None);
        assert_eq!(kind_of("ses_busy"), ResumeKind::Continue);
        assert_eq!(
            kind_of("ses_perm"),
            ResumeKind::Reprompt {
                wait_kind: "permission".into(),
                detail: "bash".into(),
            }
        );
        assert_eq!(
            kind_of("ses_q"),
            ResumeKind::Reprompt {
                wait_kind: "question".into(),
                detail: "Target".into(),
            }
        );
        // The session owning `pending_update_tool` is forced to `ResumeKind::None`.
        assert_eq!(kind_of("ses_updater"), ResumeKind::None);

        crate::ops::shutdown_all(&hub).await;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn closed_update_caller_does_not_discard_other_queues() {
        let dir = temp_dir("closed-caller");
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        opts.state_dir = Some(dir.join("state"));
        let hub = Hub::new(opts);
        let cwd = dir.to_string_lossy();
        let caller = test_session("ses_a", &cwd, SessionStatus::Running, vec![]);
        let waiting = test_session("ses_b", &cwd, SessionStatus::Idle, vec![]);
        let message = user_message(MessageSource::Human, "queued".into(), vec![]);
        waiting.lock().queue.push_back(message.clone());
        hub.insert_session(caller.clone());
        hub.insert_session(waiting.clone());
        let pending = PendingUpdateTool {
            session_id: caller.id.clone(),
            message_id: "msg_a".into(),
            call_id: "call_a".into(),
            part_index: 0,
            from_version: "1".into(),
            to_version: "2".into(),
        };
        caller.lock().closed = true;
        let scope = Scope::open(&dir, None).unwrap();
        let failed = suspend_with(&hub, &scope, "1", "2", Some(pending.clone()), |snapshot| {
            assert!(snapshot.pending_update_tool.is_none());
            anyhow::bail!("publication failed before GO")
        });
        assert!(failed.is_err());
        assert_eq!(waiting.lock().queue.front().unwrap().id, message.id);
        assert!(hub.remove_session(&caller.id).is_some());
        let snapshot = suspend_with(&hub, &scope, "1", "2", Some(pending), |snapshot| {
            assert!(snapshot.pending_update_tool.is_none());
            assert_eq!(snapshot.sessions.len(), 1);
            assert_eq!(snapshot.sessions[0].id, waiting.id);
            Ok(())
        })
        .unwrap();
        assert!(waiting.lock().queue.is_empty());
        let entries = snapshot.commit().sessions;
        assert!(load_suspended(&hub, entries[0].clone()).await.is_err());
        assert!(waiting.lock().queue.is_empty());
        crate::ops::shutdown_all(&hub).await;
        hub.store.close().expect("close departing store");
        let hub = receiver(&dir);
        let waiting = test_session("ses_b", &cwd, SessionStatus::Idle, vec![]);
        hub.insert_session(waiting.clone());
        for entry in entries {
            load_suspended(&hub, entry).await.unwrap();
        }
        assert!(hub.session(&caller.id).is_none());
        assert_eq!(waiting.lock().queue.len(), 1);
        assert!(waiting.lock().queue.front().unwrap().id == message.id);
        crate::ops::shutdown_all(&hub).await;
        hub.store.close().expect("close test session store");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn restore_after_update_settles_pending_tool_success_and_failure() {
        async fn run_case(
            name: &str,
            updated_to: &str,
            result_error: Option<&str>,
        ) -> (ToolState, String, UpdatePhase, Option<String>) {
            let dir = temp_dir(name);
            let data_dir = dir.join("data");
            let state_dir = dir.join("state");
            std::fs::create_dir_all(&state_dir).unwrap();
            let cwd = dir.to_string_lossy().to_string();

            // Persist a session with an in-flight `ref_update(action="apply")` tool call.
            {
                let mut opts = crate::HubOptions::new(data_dir.clone());
                opts.home = None;
                opts.state_dir = Some(state_dir.clone());
                let hub = Hub::new(opts);
                let msg = Message {
                    id: "msg_upd".into(),
                    role: Role::Assistant,
                    time: 100,
                    time_end: Some(100),
                    source: MessageSource::Human,
                    parts: vec![Part::Tool {
                        call_id: "call_upd".into(),
                        name: "ref_update".into(),
                        purpose: "apply update".into(),
                        input: json!({"action": "apply"}),
                        raw_input: r#"{"action":"apply"}"#.into(),
                        state: ToolState::Running,
                        output: None,
                        meta: None,
                        images: vec![],
                        time: 100,
                        time_end: None,
                        run_at: None,
                        provider_data: None,
                    }],
                    model: None,
                    agent: Some("ref".into()),
                    usage: None,
                    error: None,
                    goal_context: None,
                };
                let s = test_session("ses_upd", &cwd, SessionStatus::Running, vec![msg]);
                s.lock().force_persist = true;
                hub.store.save(s.persisted());
                hub.store.flush().unwrap();
            }

            let now = ref_proto::now_ms();
            let pt = PendingUpdateTool {
                session_id: "ses_upd".into(),
                message_id: "msg_upd".into(),
                call_id: "call_upd".into(),
                part_index: 0,
                from_version: "0.2.6".into(),
                to_version: updated_to.into(),
            };
            let resume = UpdateResume {
                created_at_ms: now,
                updated_from: "0.2.6".into(),
                updated_to: updated_to.into(),
                sessions: vec![SuspendedSession {
                    id: "ses_upd".into(),
                    queue: vec![],
                    kind: ResumeKind::None,
                }],
                pending_update_tool: Some(pt),
            };
            write_resume(&state_dir, &resume).unwrap();
            if let Some(err) = result_error {
                write_result(
                    &state_dir,
                    &UpdateResultFile {
                        created_at_ms: now,
                        from_version: "0.2.6".into(),
                        to_version: updated_to.into(),
                        error: err.into(),
                    },
                )
                .unwrap();
            }

            let mut opts = crate::HubOptions::new(data_dir);
            opts.home = None;
            opts.state_dir = Some(state_dir);
            let hub = Hub::new(opts);
            restore_after_update(&hub).await;

            let s = hub.session("ses_upd").expect("session restored");
            let (tool_state, tool_output) = {
                let st = s.lock();
                let mi = st.find_message("msg_upd").expect("assistant msg present");
                match &st.messages[mi].parts[0] {
                    Part::Tool { state, output, .. } => {
                        (*state, output.clone().unwrap_or_default())
                    }
                    other => panic!("unexpected part: {other:?}"),
                }
            };
            let upd_status = hub.update.status_for(true);
            crate::ops::shutdown_all(&hub).await;
            drop(s);
            drop(hub);
            let _ = std::fs::remove_dir_all(dir);
            (
                tool_state,
                tool_output,
                upd_status.phase,
                upd_status.just_updated_from,
            )
        }

        // 1. Success: running version matches updated_to without error.
        let (st_ok, out_ok, _phase_ok, just_ok) =
            run_case("settle-ok", ref_proto::APP_VERSION, None).await;
        assert_eq!(st_ok, ToolState::Done);
        assert_eq!(
            out_ok,
            format!(
                "Updated successfully from 0.2.6 to {}.",
                ref_proto::APP_VERSION
            )
        );
        assert_eq!(just_ok.as_deref(), Some("0.2.6"));

        // 2. Failure with update-result.json error file.
        let (st_err, out_err, phase_err, just_err) =
            run_case("settle-err", "0.2.7", Some("file locked")).await;
        assert_eq!(st_err, ToolState::Error);
        assert_eq!(out_err, "Update from 0.2.6 to 0.2.7 failed: file locked");
        assert_eq!(phase_err, UpdatePhase::Error);
        assert_eq!(just_err, None);

        // 3. Failure without error file (version mismatch / aborted before swap).
        let (st_mis, out_mis, _phase_mis, just_mis) =
            run_case("settle-mismatch", "99.99.99", None).await;
        assert_eq!(st_mis, ToolState::Error);
        assert_eq!(
            out_mis,
            format!(
                "Update from 0.2.6 to 99.99.99 did not complete; still running {}.",
                ref_proto::APP_VERSION
            )
        );
        assert_eq!(just_mis, None);
    }

    #[tokio::test]
    async fn resume_by_kind_text_depends_on_cause() {
        let dir = temp_dir("cause");
        let mut opts = crate::HubOptions::new(dir.join("data"));
        opts.home = None;
        let hub = Hub::new(opts);
        let cwd = dir.to_string_lossy().to_string();

        let reprompt = ResumeKind::Reprompt {
            wait_kind: "permission".into(),
            detail: "bash".into(),
        };
        let cases = [
            (
                ResumeKind::Continue,
                RestartCause::Update,
                "paused for a ref update restart and has been restored",
            ),
            (
                ResumeKind::Continue,
                RestartCause::Stopped,
                "ref-server stopped while this session was working",
            ),
            (
                reprompt.clone(),
                RestartCause::Update,
                "update restart while waiting for user input (permission: bash)",
            ),
            (
                reprompt,
                RestartCause::Stopped,
                "stopped while this session was waiting for user input (permission: bash)",
            ),
        ];
        for (i, (kind, cause, expected)) in cases.into_iter().enumerate() {
            let s = test_session(&format!("ses_{i}"), &cwd, SessionStatus::Idle, vec![]);
            hub.insert_session(s.clone());
            resume_by_kind(&hub, &s, kind, cause);

            let sent = s.lock().messages.last().map(Message::raw_text);
            let sent = sent.expect("a reminder was sent");
            assert!(sent.starts_with(crate::session::REMINDER_PREFIX), "{sent}");
            assert!(sent.contains(expected), "{sent}");
            if cause == RestartCause::Stopped {
                // Both stopped reminders warn about the cancelled tool calls.
                assert!(sent.contains(STOPPED_TOOLS_NOTE), "{sent}");
            }
        }

        let idle = test_session("ses_idle", &cwd, SessionStatus::Idle, vec![]);
        hub.insert_session(idle.clone());
        resume_by_kind(&hub, &idle, ResumeKind::None, RestartCause::Stopped);
        {
            let st = idle.lock();
            assert!(st.messages.is_empty());
            assert!(st.run.is_none());
        }

        crate::ops::shutdown_all(&hub).await;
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

    #[cfg(all(windows, ref_setup_fixture))]
    async fn managed_reader(
        dir: &Path,
        identity: &Identity,
        last: &Outcome,
    ) -> anyhow::Result<Option<(Claimed, Arc<ManagedResult>)>> {
        let root = temp_dir("managed-reader");
        let hub = receiver(&root);
        let Admission::Owner(owner) = RestoreOwner::begin(&hub) else {
            anyhow::bail!(SLOT_ERROR)
        };
        let result = claim_managed(dir, identity, last, None, &owner).await;
        owner.finish(result.is_ok());
        hub.store.close().map_err(anyhow::Error::msg)?;
        drop((owner, hub));
        std::fs::remove_dir_all(root)?;
        result
    }

    #[cfg(all(windows, ref_setup_fixture))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn managed_loss_retains_feedback() -> anyhow::Result<()> {
        let base = Path::new(env!("REF_SETUP_FIXTURE_ROOT")).join("handoff");
        let identity = super::super::fixture_owner(&base.join("ref"));
        let last = txn::last(&identity)?.context(SLOT_ERROR)?;
        let state = base.join("loss-state");
        std::fs::create_dir(&state)?;
        let dir = handoff_dir(&state, identity.install_id, last.tx_id)?;
        reserve(&dir)?;
        let now = ref_proto::now_ms();
        let body = ManagedResume {
            install_id: identity.install_id,
            tx_id: last.tx_id,
            resume: UpdateResume {
                created_at_ms: now,
                updated_from: last.from_version.clone(),
                updated_to: last.to_version.clone(),
                sessions: vec![],
                pending_update_tool: None,
            },
        };
        let report = ManagedResult {
            install_id: identity.install_id,
            tx_id: last.tx_id,
            created_at_ms: now,
            from_version: last.from_version.clone(),
            to_version: last.to_version.clone(),
            restart: Restart::Failed,
            decision: Some(last.decision),
            receiver: None,
            error: Some("private failure\nsecond line".into()),
        };
        let expected = serde_json::to_vec(&report)?;
        publish_once(&resume_path(&dir), &serde_json::to_vec(&body)?)?;
        publish_once(&result_path(&dir), &expected)?;
        drop((body, report));
        let root = temp_dir("managed-loss");
        let hub = receiver(&root);
        let Admission::Owner(owner) = RestoreOwner::begin(&hub) else {
            anyhow::bail!(SLOT_ERROR)
        };
        hub.update
            .claim_step
            .arm(Step::FeedbackRemoved, || anyhow::bail!("lost report reply"));
        assert!(
            claim_managed(&dir, &identity, &last, None, &owner)
                .await
                .is_err()
        );
        drop(owner); // no finish: the independent task lost its result
        assert!(!result_path(&dir).exists() && dir.join(CLAIMED_FILE).exists());
        assert!(hub.update.session_edit().is_err());
        let recovery = lock(&hub.update.recovery).clone().unwrap();
        assert!(recovery.issued.load(Ordering::Acquire));
        assert!(matches!(lock(&recovery.incoming).as_ref(),
            Some(Incoming::Managed { resume, feedback }) if resume.created_at_ms == now
                && serde_json::to_vec(feedback.as_ref())? == expected));
        hub.store.close().map_err(anyhow::Error::msg)?;
        drop(hub);
        std::fs::remove_dir_all(root)?;
        std::fs::remove_dir_all(state)?;
        Ok(())
    }

    #[cfg(all(windows, ref_setup_fixture))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claim_managed_once() -> anyhow::Result<()> {
        let base = Path::new(env!("REF_SETUP_FIXTURE_ROOT")).join("handoff");
        let owner = super::super::fixture_owner(&base.join("ref"));
        let last = txn::last(&owner)?.unwrap();
        assert_eq!(last.decision, Decision::Committed);
        let state = base.join("claim-state");
        std::fs::create_dir(&state)?;
        let dir = handoff_dir(&state, owner.install_id, last.tx_id)?;
        assert!(managed_reader(&dir, &owner, &last).await?.is_none());
        ensure_no_pending(&state, &owner)?;
        reserve(&dir)?;
        assert!(reserve(&dir).is_err());
        let mut resume = ManagedResume {
            install_id: owner.install_id,
            tx_id: last.tx_id,
            resume: UpdateResume {
                created_at_ms: ref_proto::now_ms(),
                updated_from: last.from_version.clone(),
                updated_to: last.to_version.clone(),
                sessions: Vec::new(),
                pending_update_tool: None,
            },
        };
        let path = resume_path(&dir);
        let result = result_path(&dir);
        let data = serde_json::to_vec(&resume)?;
        publish_once(&path, &data)?;
        assert!(publish_once(&path, b"unexpected").is_err());
        assert_eq!(std::fs::read(&path)?, data);
        assert!(ensure_no_pending(&state, &owner).is_err());
        let denied = File::options().read(true).share_mode(0).open(&path)?;
        let failure = ensure_no_pending(&state, &owner).unwrap_err();
        assert_eq!(
            failure
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error),
            Some(32)
        );
        drop(denied);
        resume.resume.created_at_ms -= RESUME_TTL_MS + 1;
        std::fs::write(&path, serde_json::to_vec(&resume)?)?;
        ensure_no_pending(&state, &owner)?;
        assert!(managed_reader(&dir, &owner, &last).await.is_err());
        std::fs::write(&path, &data)?;
        let pending = managed_reader(&dir, &owner, &last);
        tokio::pin!(pending);
        assert!(futures_util::poll!(&mut pending).is_pending());
        let mut feedback = ManagedResult {
            install_id: owner.install_id,
            tx_id: last.tx_id,
            created_at_ms: ref_proto::now_ms(),
            from_version: last.from_version.clone(),
            to_version: last.to_version.clone(),
            decision: Some(last.decision),
            restart: Restart::Failed,
            receiver: None,
            error: Some("Update committed but restart failed".into()),
        };
        feedback.tx_id.0[0] ^= 1;
        publish_once(&result, &serde_json::to_vec(&feedback)?)?;
        assert!(pending.await.is_err());
        assert!(path.is_file());
        feedback.tx_id = last.tx_id;
        feedback.to_version.push('x');
        assert!(verify_result(&feedback, &owner, &last).is_err());
        assert_eq!(feedback.to_version.pop(), Some('x'));
        feedback.created_at_ms -= RESUME_TTL_MS + 1;
        assert!(verify_result(&feedback, &owner, &last).is_err());
        feedback.created_at_ms = ref_proto::now_ms();
        std::fs::write(&result, b"{}")?;
        assert!(managed_reader(&dir, &owner, &last).await.is_err());
        std::fs::write(&result, serde_json::to_vec(&feedback)?)?;
        let deny_delete = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)?;
        assert!(managed_reader(&dir, &owner, &last).await.is_err());
        drop(deny_delete);
        let claimed = dir.join(CLAIMED_FILE);
        std::fs::write(&claimed, b"existing")?;
        assert!(managed_reader(&dir, &owner, &last).await.is_err());
        assert_eq!(std::fs::read(&claimed)?, b"existing");
        std::fs::remove_file(claimed)?;
        std::fs::remove_file(&result)?;
        // Separate blocking threads both observe a missing report. Hold both
        // there while the second updater obtains the writer and rechecks last.
        let barrier = Arc::new(tokio::sync::Barrier::new(3));
        let contender = || {
            let (dir, owner, last) = (dir.clone(), owner.clone(), last.clone());
            let barrier = barrier.clone();
            let runtime = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                runtime.block_on(async move {
                    let claim = managed_reader(&dir, &owner, &last);
                    tokio::pin!(claim);
                    let waiting = futures_util::poll!(&mut claim).is_pending();
                    tokio::time::timeout(FEEDBACK_WAIT, barrier.wait())
                        .await
                        .unwrap();
                    tokio::time::timeout(FEEDBACK_WAIT, barrier.wait())
                        .await
                        .unwrap();
                    assert!(waiting);
                    claim.await
                })
            })
        };
        let (a, b) = (contender(), contender());
        tokio::time::timeout(FEEDBACK_WAIT, barrier.wait()).await?;
        publish_once(&result, &serde_json::to_vec(&feedback)?)?;
        let writer = ref_win_install::lock(&owner, false)?;
        let blocked = ensure_no_pending(&state, writer.owner());
        drop(writer);
        tokio::time::timeout(FEEDBACK_WAIT, barrier.wait()).await?;
        assert!(blocked.is_err());
        let (a, b) = tokio::join!(a, b);
        let mut claims = 0;
        for result in [a?, b?] {
            match result {
                Ok(Some(_)) => claims += 1,
                Ok(None) => {}
                Err(e) => assert_eq!(
                    e.downcast_ref::<io::Error>()
                        .and_then(io::Error::raw_os_error),
                    Some(32)
                ),
            }
        }
        assert_eq!(claims, 1);
        ensure_no_pending(&state, &owner)?;
        assert!(managed_reader(&dir, &owner, &last).await?.is_none());
        assert!(!path.exists());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn restart_feedback_precedes_success() {
        let mut last = Outcome {
            tx_id: Id([1; 16]),
            decision: Decision::Committed,
            failure: None,
            from_version: "1.0.0".into(),
            to_version: "2.0.0".into(),
        };
        let mut result = ManagedResult {
            install_id: Id([2; 16]),
            tx_id: last.tx_id,
            created_at_ms: ref_proto::now_ms(),
            from_version: last.from_version.clone(),
            to_version: last.to_version.clone(),
            decision: Some(Decision::Committed),
            restart: Restart::Failed,
            receiver: Some((std::process::id(), 1)),
            error: Some("frontend failed".into()),
        };
        let version = "2.0.0";
        assert!(!restart_succeeded(&last, &result, version, version));
        result.restart = Restart::Started;
        assert!(!restart_succeeded(&last, &result, version, version));
        result.error = None;
        assert!(restart_succeeded(&last, &result, version, version));
        result.receiver = None;
        assert!(!restart_succeeded(&last, &result, version, version));
        last.decision = Decision::RolledBack;
        assert!(!restart_succeeded(&last, &result, version, version));
    }

    #[cfg(windows)]
    #[test]
    fn managed_success_requires_commit() {
        use ref_win_install::{Decision, Id, Outcome};

        let mut result = Outcome {
            tx_id: Id([3; 16]),
            decision: Decision::Committed,
            from_version: "2.0.0".into(),
            to_version: "1.0.0-rc.1".into(),
            failure: None,
        };
        let target = "1.0.0-rc.1";
        assert!(managed_success(&result, target, target));
        assert!(!managed_success(&result, "2.0.0", target));
        assert!(!managed_success(&result, "2.0.0", "2.0.0"));
        for decision in [Decision::Cancelled, Decision::RolledBack] {
            result.decision = decision;
            assert!(!managed_success(&result, target, target));
        }
    }

    #[cfg(windows)]
    #[test]
    fn managed_handoff_is_scoped_by_install_and_attempt() {
        use ref_win_install::Id;

        let dir = temp_dir("handoff");
        let a = Id([1; 16]);
        let b = Id([2; 16]);
        let here = handoff_dir(&dir, a, b).unwrap();
        let res = UpdateResume {
            created_at_ms: ref_proto::now_ms(),
            updated_from: "0.2.6".into(),
            updated_to: "0.2.7".into(),
            sessions: Vec::new(),
            pending_update_tool: None,
        };
        write_resume(&here, &res).unwrap();
        assert!(consume_resume(&dir).is_none());
        assert!(consume_resume(&handoff_dir(&dir, b, b).unwrap()).is_none());
        assert!(consume_resume(&handoff_dir(&dir, a, a).unwrap()).is_none());
        assert!(consume_resume(&here).is_some());
        assert!(consume_resume(&here).is_none());
        std::fs::remove_dir_all(dir).unwrap();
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
