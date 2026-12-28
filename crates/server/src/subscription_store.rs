//! Local subscription storage. All operations here are synchronous: the caller holds
//! config_files_lock and runs the entire critical section on a blocking worker. No
//! network requests, config expansion or editor drafts belong in this module.

use crate::api::ApiError;
use crate::config_files::{self, ResolvedProfile, resolve_profile};
use crate::subscription_patch::{self as patch, Patch};
use crate::subscriptions::{SUBSCRIPTIONS_STATE_FILE, SubscriptionState};
use ref_config::{PROFILES_FILE, ProfileManifest, SubscriptionSpec};
use ref_proto::{ERR_CONFIG_COMMIT_UNKNOWN, ERR_CONFIG_STALE, ERR_CONFIG_UNAVAILABLE, EditStatus};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LOCK: &str = "subscriptions.lock";
const TXN: &str = "subscriptions.txn";
const PARENT_LOCK: &str = ".ref-subscriptions.lock";
const MIB: usize = 1 << 20;
const MAX_MANIFEST: usize = MIB;
const MAX_ITEM: usize = 16 * MIB;
const MAX_STATES: usize = 32 * MIB;
const MAX_LOCAL: usize = 8 * MIB;
const LIMITS: [usize; 3] = [MAX_LOCAL, MAX_STATES, MAX_MANIFEST];
const MAX_LOG: usize = 112 * MIB;
const VERSION: u32 = 1;

type Result<T> = std::result::Result<T, ApiError>;

fn unavailable() -> ApiError {
    ApiError::coded(ERR_CONFIG_UNAVAILABLE, "Config storage is unavailable or unsafe.")
}

fn stale() -> ApiError {
    ApiError::coded(ERR_CONFIG_STALE, "Config changed. Read it again before saving.")
}

fn unknown() -> ApiError {
    ApiError::coded(ERR_CONFIG_COMMIT_UNKNOWN, "Config recovery required. Read again before retrying.")
}

fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(unavailable()) }
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    #[cfg(all(test, target_os = "linux"))]
    let _timing = (bytes.len() >= 16 * 1024).then(|| migration_probe::span(Mp::Digest, bytes.len()));
    format!("{:x}", Sha256::digest(bytes))
}

fn token() -> String {
    format!("{:032x}", rand::random::<u128>())
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    pub(crate) raw: String,
    pub(crate) sha256: String,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) schema: u32,
    pub(crate) binding: String,
    pub(crate) source_sha256: String,
    pub(crate) revision: String,
    pub(crate) base: String,
    pub(crate) patch: Patch,
    pub(crate) candidate: Option<Candidate>,
    pub(crate) effective_sha256: String,
    pub(crate) blocked: Vec<String>,
    pub(crate) trust_required: bool,
    // Detect moving a valid state entry to another profile, out-of-band changes
    // to the spec, or removing just one of the otherwise optional fields.
    seal: String,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Record(<private>)")
    }
}

impl Record {
    pub(crate) fn new(url: &str, base: String) -> Self {
        Self {
            schema: VERSION,
            binding: token(),
            source_sha256: sha256(url.as_bytes()),
            revision: token(),
            effective_sha256: sha256(base.as_bytes()),
            base,
            patch: Patch::default(),
            candidate: None,
            blocked: Vec::new(),
            trust_required: false,
            seal: String::new(),
        }
    }

    pub(crate) fn renew(&mut self) {
        self.revision = token();
        for op in &mut self.patch.0 {
            op.id.get_or_insert_with(token);
        }
    }

    fn reseal(&mut self, key: &str, spec: &SubscriptionSpec) -> Result<()> {
        self.seal.clear();
        self.seal = sha256(&encode(&(key, spec, &*self))?);
        Ok(())
    }
}

pub(crate) struct CommitPlan {
    pub(crate) manifest: ProfileManifest,
    pub(crate) state: Option<SubscriptionState>,
    pub(crate) effective: Option<Vec<u8>>,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) file: String,
    pub(crate) revision: String,
    pub(crate) target: ResolvedProfile,
    pub(crate) manifest: ProfileManifest,
    pub(crate) spec: Option<SubscriptionSpec>,
    pub(crate) state: Option<SubscriptionState>,
    pub(crate) effective: Option<Vec<u8>>,
    pub(crate) status: Option<EditStatus>,
    home: Option<PathBuf>,
    identity: Option<FileId>,
    manifest_stamp: Stamp,
    state_stamp: Option<Stamp>,
}

impl Snapshot {
    pub(crate) fn record(&self) -> Option<&Record> {
        self.state.as_ref()?.record.as_ref()
    }

    // Other profiles may change during the HTTP request. They are not part of
    // this comparison; the new plan must use the freshly reloaded manifest.
    pub(crate) fn same_target(&self, other: &Self) -> bool {
        self.target == other.target
            && self.spec == other.spec
            && self.revision == other.revision
            && self.identity == other.identity
            && self.effective == other.effective
            && self.state == other.state
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct FileId(u64, u64);

#[cfg(unix)]
fn file_id(file: &File, private: bool) -> Result<FileId> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().map_err(|_| unavailable())?;
    require(meta.is_file() && meta.nlink() == 1)?;
    if private {
        // SAFETY: geteuid has no preconditions.
        require(meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0)?;
    }
    Ok(FileId(meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn file_id(file: &File, private: bool) -> Result<FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file remains open and info is writable for the call.
    require(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0)?;
    require(info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 && info.nNumberOfLinks == 1)?;
    if private {
        crate::update::check_private(file).map_err(|_| unavailable())?;
    }
    Ok(FileId(
        info.dwVolumeSerialNumber.into(),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

fn directory_handle(dir: &Path) -> Result<File> {
    let mut opts = File::options();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        };
        opts.access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(dir).map_err(|_| unavailable())
}

fn directory_id(dir: &Path) -> Result<FileId> {
    let inspect = |file: &File| -> Result<FileId> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = file.metadata().map_err(|_| unavailable())?;
            require(meta.is_dir())?;
            Ok(FileId(meta.dev(), meta.ino()))
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
                GetFileInformationByHandle,
            };
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: the directory handle and the output buffer outlive the call.
            require(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0)?;
            require(info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)
                == FILE_ATTRIBUTE_DIRECTORY)?;
            Ok(FileId(
                info.dwVolumeSerialNumber.into(),
                (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            ))
        }
    };
    let handle = directory_handle(dir)?;
    let id = inspect(&handle)?;
    require(inspect(&directory_handle(dir)?)? == id)?;
    Ok(id)
}

#[cfg(unix)]
fn create_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options().read(true).write(true).mode(0o600).create_new(true).open(path)
}

#[cfg(windows)]
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    name.push(0);
    Ok(name)
}

#[cfg(windows)]
fn create_private(path: &Path) -> io::Result<File> {
    create_windows(path, false)?.ok_or_else(|| io::ErrorKind::InvalidInput.into())
}

#[cfg(windows)]
fn create_windows(path: &Path, directory: bool) -> io::Result<Option<File>> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorA, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let name = wide(path)?;
    let dacl = crate::update::user_dacl().map_err(|_| io::ErrorKind::PermissionDenied)?;
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: the strings are NUL-terminated; CreateFileW copies the security
    // descriptor before LocalFree. A successful handle is owned by File.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorA(
            dacl.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut(),
        ) == 0 {
            return Err(io::Error::last_os_error());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        if directory {
            let ok = CreateDirectoryW(name.as_ptr(), &attrs);
            let err = io::Error::last_os_error();
            LocalFree(descriptor);
            return if ok == 0 { Err(err) } else { Ok(None) };
        }
        let handle = CreateFileW(
            name.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attrs, CREATE_NEW, 0, std::ptr::null_mut(),
        );
        let result = if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(Some(File::from_raw_handle(handle)))
        };
        LocalFree(descriptor);
        result
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(unavailable()),
    };
    require(!meta.is_symlink())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        require(meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)?;
    }
    Ok(Some(meta))
}

fn directory(path: &Path, create: bool) -> Result<()> {
    let absolute = std::path::absolute(path).map_err(|_| unavailable())?;
    for part in absolute.ancestors().collect::<Vec<_>>().into_iter().rev() {
        #[cfg(target_os = "macos")]
        if part == Path::new("/tmp") || part == Path::new("/var") {
            // System aliases, e.g. /var/folders used by std::env::temp_dir.
            continue;
        }
        #[cfg(windows)]
        if !part.is_absolute() {
            continue;
        }
        match metadata(part)? {
            Some(m) => require(m.is_dir())?,
            None if !create => break,
            None => {
                #[cfg(unix)]
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                #[cfg(unix)]
                let result = builder.create(part);
                #[cfg(windows)]
                let result = create_windows(part, true).map(|_| ());
                match result {
                    Ok(()) => sync_parent(part)?,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        require(metadata(part)?.is_some_and(|m| m.is_dir()))?;
                    }
                    Err(_) => return Err(unavailable()),
                }
            }
        }
    }
    Ok(())
}

fn open(path: &Path, write: bool) -> Result<Option<File>> {
    let Some(meta) = metadata(path)? else { return Ok(None) };
    require(meta.is_file())?;
    let mut opts = File::options();
    opts.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path).map(Some).map_err(|_| unavailable())
}

// Existing directories may contain unrelated user files. Do not chmod or
// rewrite their ACLs. In particular another user must not be able to swap
// the lock or journal between an identity check and publication.
#[cfg(unix)]
fn check_parent(dir: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = metadata(dir)?.ok_or_else(unavailable)?;
    // SAFETY: geteuid has no preconditions.
    require(meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0)
}

#[cfg(windows)]
fn check_parent(dir: &Path) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL,
    };
    let file = File::options()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
        .map_err(|_| unavailable())?;
    crate::update::check_private(&file).map_err(|_| unavailable())
}

fn acquire(path: &Path, create: bool, exclusive: bool) -> Result<File> {
    acquire_until(path, create, exclusive, Instant::now() + Duration::from_secs(3))
}

fn acquire_until(path: &Path, create: bool, exclusive: bool, until: Instant) -> Result<File> {
    let file = if create {
        match create_private(path) {
            Ok(file) => {
                #[cfg(all(test, target_os = "linux"))]
                let timing = migration_probe::span(Mp::FileSync, 0);
                file.sync_all().map_err(|_| unavailable())?;
                #[cfg(all(test, target_os = "linux"))]
                drop(timing);
                sync_parent(path)?;
                file
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                open(path, exclusive)?.ok_or_else(unavailable)?
            }
            Err(_) => return Err(unavailable()),
        }
    } else {
        open(path, exclusive)?.ok_or_else(unavailable)?
    };
    let id = file_id(&file, true)?;
    #[cfg(all(test, target_os = "linux"))]
    let attempt = migration_probe::lock_span(path, exclusive);
    loop {
        let result = if exclusive { file.try_lock() } else { file.try_lock_shared() };
        match result {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                #[cfg(all(test, target_os = "linux"))]
                let _timing = migration_probe::span(Mp::Wait, 0);
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(unavailable()),
        }
    }
    #[cfg(all(test, target_os = "linux"))]
    migration_probe::mark(Mp::Acquired, 0);
    #[cfg(all(test, target_os = "linux"))]
    drop(attempt);
    require(file_id(&open(path, false)?.ok_or_else(unavailable)?, true)? == id)?;
    #[cfg(test)]
    if path.file_name() == Some(std::ffi::OsStr::new(PARENT_LOCK)) {
        PARENT_TRACE.with(|trace| {
            if let Some(entries) = trace.borrow_mut().as_mut() {
                entries.push((directory_id(path.parent().unwrap()).unwrap(), exclusive));
            }
        });
    }
    Ok(file)
}

#[derive(PartialEq, Eq)]
struct Observation {
    parent: (PathBuf, FileId),
    image: Stamp,
    len: usize,
    attributes: Option<(std::time::SystemTime, String)>,
}

fn nearest_parent(path: &Path) -> Result<(PathBuf, FileId)> {
    let parent = path.parent().ok_or_else(unavailable)?;
    let absolute = std::path::absolute(parent).map_err(|_| unavailable())?;
    let mut dir = absolute.as_path();
    while metadata(dir)?.is_none() {
        dir = dir.parent().ok_or_else(unavailable)?;
    }
    let dir = canonical(dir)?;
    Ok((dir.clone(), directory_id(&dir)?))
}

fn attributes(path: &Path, image: &Stamp) -> Result<Option<(std::time::SystemTime, String)>> {
    let Some(file) = open(path, false)? else {
        return if image.is_none() { Ok(None) } else { Err(stale()) };
    };
    if Some(file_id(&file, false)?) != image.as_ref().map(|x| x.0) {
        return Err(stale());
    }
    let meta = file.metadata().map_err(|_| unavailable())?;
    #[cfg(unix)]
    let protection = {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}:{}:{}:{}", meta.mode(), meta.uid(), meta.gid(), meta.ctime(), meta.ctime_nsec())
    };
    #[cfg(windows)]
    let protection = {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Security::{
            DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity,
            OWNER_SECURITY_INFORMATION,
        };
        let mut descriptor = vec![0u8; 128 * 1024];
        let mut len = 0;
        // SAFETY: descriptor is writable for the supplied length; the file remains open.
        require(unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                descriptor.as_mut_ptr().cast(), descriptor.len() as u32, &mut len,
            ) != 0
        })?;
        format!("{}:{}", meta.file_attributes(), sha256(&descriptor[..len as usize]))
    };
    Ok(Some((meta.modified().map_err(|_| unavailable())?, protection)))
}

#[derive(Default)]
struct ReadSet {
    files: BTreeMap<PathBuf, Observation>,
    profiles: Option<Stamp>,
    states: Option<Stamp>,
}

impl ReadSet {
    fn verify_files(&self, except: Option<&Path>) -> Result<()> {
        for (path, seen) in &self.files {
            if Some(path.as_path()) == except {
                continue;
            }
            check_path(path)?;
            if nearest_parent(path)? != seen.parent
                || attributes(path, &seen.image)? != seen.attributes
                || stamp(&read(path, seen.len, false)?) != seen.image
            {
                return Err(stale());
            }
        }
        Ok(())
    }

    fn verify(&self, dir: &Path) -> Result<()> {
        self.verify_files(None)?;
        for (expected, name, max, private) in [
            (&self.profiles, PROFILES_FILE, MAX_MANIFEST, false),
            (&self.states, SUBSCRIPTIONS_STATE_FILE, MAX_STATES, true),
        ] {
            if let Some(expected) = expected && &stamp(&read(&dir.join(name), max, private)?) != expected {
                return Err(stale());
            }
        }
        Ok(())
    }
}

struct ParentLock {
    dir: PathBuf,
    file: Option<std::sync::Arc<File>>,
    exclusive: bool,
    stable: bool,
}

impl ParentLock {
    fn check(&self, id: FileId) -> Result<()> {
        directory(&self.dir, false)?;
        if directory_id(&self.dir)? != id {
            return Err(stale());
        }
        check_held(&self.dir.join(PARENT_LOCK), self.file.as_deref())?;
        if self.stable && self.file.is_none() && !readonly_parent(&self.dir)? {
            return Err(stale());
        }
        Ok(())
    }
}

pub(crate) struct StoreGuard {
    dir: PathBuf,
    file: Option<File>,
    exclusive: bool,
    reading: bool,
    preview: bool,
    pending: std::cell::Cell<bool>,
    reads: std::cell::RefCell<ReadSet>,
    parents: std::cell::RefCell<BTreeMap<FileId, ParentLock>>,
    lost: std::cell::Cell<bool>,
    until: std::cell::Cell<Option<Instant>>,
}

impl StoreGuard {
    fn new(dir: &Path, file: Option<File>, exclusive: bool) -> Result<Self> {
        let mut reads = ReadSet::default();
        if !exclusive {
            if decision_present(dir)? {
                return Err(unknown());
            }
            reads.profiles = Some(stamp(&read(&dir.join(PROFILES_FILE), MAX_MANIFEST, false)?));
        }
        Ok(Self {
            dir: dir.to_owned(),
            file,
            exclusive,
            reading: !exclusive,
            preview: false,
            pending: Default::default(),
            reads: std::cell::RefCell::new(reads),
            parents: Default::default(),
            lost: Default::default(),
            until: Default::default(),
        })
    }

    fn reset(&self) {
        self.reads.take();
        self.parents.take();
        self.until.set(None);
    }

    fn deadline(&self) -> Instant {
        let until = self.until.get().unwrap_or_else(|| Instant::now() + Duration::from_secs(3));
        self.until.set(Some(until));
        until
    }

    // A local create may have made intermediate directories since its first
    // missing-file snapshot. The original ancestor and absence must survive.
    fn created_parent(&self, path: &Path) -> Result<()> {
        let mut reads = self.reads.borrow_mut();
        if let Some(old) = reads.files.get_mut(path) && old.image.is_none() {
            let now = nearest_parent(path)?;
            if now != old.parent {
                if self.reading || !now.0.starts_with(&old.parent.0)
                    || directory_id(&old.parent.0)? != old.parent.1 || metadata(path)?.is_some()
                {
                    return Err(stale());
                }
                old.parent = now;
            }
        }
        Ok(())
    }

    fn observe_parent(&self, path: &Path) -> Result<()> {
        let dir = canonical(path.parent().ok_or_else(unavailable)?)?;
        if metadata(&dir)?.is_none() {
            require(!self.preview)?;
            return Ok(());
        }
        let id = directory_id(&dir)?;
        if let Some(parent) = self.parents.borrow().get(&id) {
            return parent.check(id).inspect_err(|_| self.lost.set(true));
        }
        let lock = dir.join(PARENT_LOCK);
        // A list may filter unavailable rows. Once a lock has been seen,
        // an unverified failure must instead invalidate the whole batch.
        let invalidate = |err| {
            self.lost.set(true);
            lock_error(&self.dir, self.pending.get(), err)
        };
        let file = if let Some(seen) = open(&lock, false).map_err(invalidate)? {
            let first = file_id(&seen, true).map_err(invalidate)?;
            if self.parents.borrow().range(id..).any(|(_, p)| p.file.is_some()) {
                return self.reorder(Some((id, dir, seen)), None, false)
                    .map_err(|err| lock_error(&self.dir, self.pending.get(), err));
            }
            let held = match acquire_until(&lock, false, false, self.deadline()) {
                Ok(file) => file,
                Err(err) => {
                    check_held(&lock, Some(&seen)).map_err(invalidate)?;
                    if directory_id(&dir).map_err(invalidate)? != id {
                        return Err(invalidate(stale()));
                    }
                    // acquire_until deliberately hides the OS error. Only a
                    // confirmed WouldBlock in lock order is a busy row.
                    if !matches!(seen.try_lock_shared(), Err(TryLockError::WouldBlock)) {
                        return Err(invalidate(err));
                    }
                    self.verify().map_err(invalidate)?;
                    check_held(&lock, Some(&seen)).map_err(invalidate)?;
                    return Err(err);
                }
            };
            if file_id(&held, true).map_err(invalidate)? != first {
                return Err(invalidate(stale()));
            }
            Some(std::sync::Arc::new(held))
        } else {
            require(!self.preview)?;
            None
        };
        let parent = ParentLock { dir, file, exclusive: false, stable: false };
        parent.check(id).map_err(invalidate)?;
        self.parents.borrow_mut().insert(id, parent);
        Ok(())
    }

    // Release only before side effects. Preserve every lock identity across
    // the gap, and re-read all earlier observations before exposing new data.
    fn reorder(
        &self, add: Option<(FileId, PathBuf, File)>, writer: Option<FileId>, stable: bool,
    ) -> Result<()> {
        let adding = add.is_some();
        let invalidate_add = |_: &ApiError| {
            if adding {
                self.lost.set(true);
            }
        };
        self.check_lock().inspect_err(invalidate_add)?;
        let mut ids = BTreeMap::new();
        for (id, parent) in self.parents.borrow().iter() {
            let prior = parent.file.as_ref().map(|f| file_id(f, true)).transpose()
                .inspect_err(invalidate_add)?;
            ids.insert(*id, prior);
        }
        let mut parents = self.parents.take();
        for parent in parents.values_mut() {
            parent.file = None;
        }
        // A failed first lock creation is an ordinary preflight rejection
        // if no earlier handle has been released (e.g. read-only migration).
        self.lost.set(ids.values().any(Option::is_some));
        #[cfg(test)]
        pause_at("relock", &self.dir);
        let added = add.map(|(id, dir, seen)| {
            parents.insert(id, ParentLock { dir, file: None, exclusive: false, stable: false });
            (id, seen)
        });
        let mut skipped = None;
        let until = self.deadline();
        for (id, parent) in &mut parents {
            let lock = parent.dir.join(PARENT_LOCK);
            let prior = ids.get(id).copied().flatten();
            let exclusive = parent.exclusive || writer == Some(*id);
            let stable = stable || parent.stable;
            let file = if let Some((_, seen)) = added.as_ref().filter(|(added_id, _)| added_id == id) {
                // This is not a new, possibly lock-free parent. Pin the
                // first handle through the entire gap; never create a lock.
                match acquire_until(&lock, false, false, until) {
                    Ok(file) => {
                        if file_id(&file, true)? != file_id(seen, true)? {
                            return Err(stale());
                        }
                        Some(file)
                    }
                    Err(err) => {
                        check_held(&lock, Some(seen))?;
                        if directory_id(&parent.dir)? != *id {
                            return Err(stale());
                        }
                        if !matches!(seen.try_lock_shared(), Err(TryLockError::WouldBlock)) {
                            return Err(err);
                        }
                        skipped = Some(err);
                        continue;
                    }
                }
            } else {
                if prior.is_none() && metadata(&lock)?.is_some() {
                    return Err(stale());
                }
                parent_file(&parent.dir, exclusive, stable, prior.is_none(), until)?
            };
            if prior.is_some() && file.as_ref().map(|f| file_id(f, true)).transpose()? != prior {
                return Err(stale());
            }
            parent.file = file.map(std::sync::Arc::new);
            parent.exclusive = exclusive;
            parent.stable = stable;
            parent.check(*id)?;
        }
        let busy = if let (Some((id, seen)), Some(_)) = (&added, &skipped) {
            Some((id, seen, parents.remove(id).ok_or_else(stale)?))
        } else {
            None
        };
        self.parents.replace(parents);
        self.reads.borrow().verify(&self.dir)?;
        if let Some((id, seen, parent)) = busy {
            if directory_id(&parent.dir)? != *id {
                return Err(stale());
            }
            check_held(&parent.dir.join(PARENT_LOCK), Some(seen))?;
        }
        self.lost.set(false);
        self.check_lock().inspect_err(invalidate_add)?;
        if let Some(err) = skipped { return Err(err); }
        Ok(())
    }

    fn relock(&self, writer: Option<&Path>) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let _timing = migration_probe::span(Mp::Relock, 0);
        let writer = writer.map(|path| {
            directory_id(path.parent().ok_or_else(unavailable)?)
        }).transpose()?;
        if let Some(id) = writer {
            require(self.parents.borrow().contains_key(&id))?;
        }
        let upgrade = self.parents.borrow().iter().any(|(id, p)| {
            (writer == Some(*id) && !p.exclusive) || (p.file.is_none() && !p.stable)
        });
        if upgrade {
            self.reorder(None, writer, true)?;
        }
        self.verify()
    }

    fn check_lock(&self) -> Result<()> {
        check_root(&self.dir)?;
        check_held(&self.dir.join(LOCK), self.file.as_ref())?;
        require(!self.lost.get())?;
        for (id, parent) in self.parents.borrow().iter() {
            parent.check(*id)?;
        }
        Ok(())
    }

    fn check_read(&self) -> Result<()> {
        self.check_lock().map_err(|err| lock_error(&self.dir, self.pending.get(), err))?;
        if decision_present(&self.dir)? {
            return Err(unknown());
        }
        Ok(())
    }

    fn verify(&self) -> Result<()> {
        self.check_read()?;
        self.reads.borrow().verify(&self.dir).map_err(|err| lock_error(&self.dir, false, err))?;
        self.check_read()
    }

    pub(crate) fn finish_read(&self) -> Result<()> {
        self.verify()?;
        // Write callers explicitly finish the pre-COW/remove batch at the
        // last CAS. Their response starts a new batch under the same locks.
        if !self.reading {
            self.reads.take();
        }
        Ok(())
    }
}

fn check_root(dir: &Path) -> Result<()> {
    config_files::verify_regular_config_dir(dir).map_err(|_| {
        ApiError::coded(ERR_CONFIG_UNAVAILABLE, "Config directory must be a regular directory.")
    })?;
    directory(dir, false)
}

// A hint only. Recovery always reads the actual decision again under the
// original root lock. Never follow, create, repair or discard evidence here.
fn decision_present(dir: &Path) -> Result<bool> {
    match metadata(&dir.join(TXN)).map_err(|_| unknown())? {
        None => Ok(false),
        Some(m) if m.is_file() => Ok(true),
        Some(_) => Err(unknown()),
    }
}

fn lock_error(dir: &Path, seen: bool, err: ApiError) -> ApiError {
    if seen || check_root(dir).is_err() || !matches!(decision_present(dir), Ok(false)) {
        unknown()
    } else {
        err
    }
}

pub(crate) fn lock(dir: &Path, create: bool) -> Result<StoreGuard> {
    check_root(dir)?;
    if create {
        directory(dir, true)?;
    }
    let seen = decision_present(dir)?;
    let path = dir.join(LOCK);
    (|| {
        if seen && !create {
            return Err(unknown());
        }
        let existing = open(&path, false)?;
        if existing.is_none() && (seen || decision_present(dir)?) {
            return Err(unknown());
        }
        let file = acquire(&path, create && existing.is_none(), create)?;
        if let Some(original) = existing && file_id(&original, true)? != file_id(&file, true)? {
            return Err(stale());
        }
        let mut guard = StoreGuard::new(dir, Some(file), create)?;
        guard.preview = !create;
        guard.pending.set(decision_present(dir)?);
        if !create {
            guard.finish_read()?;
        }
        Ok(guard)
    })().map_err(|err| lock_error(dir, seen, err))
}

fn migration_candidate(dir: &Path) -> Result<bool> {
    let m = manifest(&read(&dir.join(PROFILES_FILE), MAX_MANIFEST, false)?)?;
    if m.subscriptions.is_empty() {
        return Ok(false);
    }
    let rows = table(&read(&dir.join(SUBSCRIPTIONS_STATE_FILE), MAX_STATES, true)?)?;
    let candidates: HashSet<_> = rows.iter().filter_map(|(key, row)| {
        (legacy(row) && decode(row).is_some_and(|state| state.content_sha256.is_some()))
            .then_some(key.as_str())
    }).collect();
    // Tilde expansion depends on home, supplied only to recover().
    Ok(!candidates.is_empty() && m.subscriptions.iter().any(|spec| {
        spec.file.trim().starts_with('~') || resolve_profile(dir, None, &spec.file)
            .is_ok_and(|target| candidates.contains(target.state_key.as_str()))
    }))
}

/// Reads never mkdir. Upgrade only for a decision or possible legacy work;
/// recover always reloads the decision and each migration input under lock.
pub(crate) fn lock_read(dir: &Path) -> Result<StoreGuard> {
    check_root(dir)?;
    let mut seen = decision_present(dir)?;
    let path = dir.join(LOCK);
    (|| {
        let original = open(&path, false)?;
        let checked = |exclusive| -> Result<File> {
            let file = acquire(&path, false, exclusive)?;
            if let Some(first) = &original && file_id(first, true)? != file_id(&file, true)? {
                return Err(stale());
            }
            Ok(file)
        };
        let mut shared = if original.is_some() { Some(checked(false)?) } else { None };
        let pending = decision_present(dir)?;
        seen |= pending;
        if seen && original.is_none() {
            return Err(unknown());
        }
        if pending || (migration_candidate(dir).unwrap_or(false) && check_parent(dir).is_ok()) {
            drop(shared.take());
            #[cfg(test)]
            pause_at("upgrade", &path);
            let upgrade = if original.is_some() {
                checked(true)
            } else {
                if decision_present(dir)? {
                    return Err(unknown());
                }
                acquire(&path, true, true)
            };
            match upgrade {
                Ok(file) => {
                    let mut guard = StoreGuard::new(dir, Some(file), true)?;
                    guard.reading = true;
                    guard.pending.set(decision_present(dir)?);
                    return Ok(guard);
                }
                Err(err) if seen || decision_present(dir)? => return Err(lock_error(dir, seen, err)),
                Err(_) => {
                    // A read-only legacy root can still serve verified reads.
                    if original.is_some() || metadata(&path)?.is_some() {
                        shared = Some(checked(false)?);
                    }
                }
            }
        }
        let guard = StoreGuard::new(dir, shared, false)?;
        guard.finish_read()?;
        Ok(guard)
    })().map_err(|err| lock_error(dir, seen, err))
}

pub(crate) fn cleanup(dir: &Path) {
    if check_root(dir).is_ok()
        && fs::read_dir(dir).is_ok_and(|mut it| {
            it.any(|e| e.is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".tmp.json")))
        })
        && check_parent(dir).is_ok()
        && let Ok(guard) = lock(dir, true)
        && guard.finish_read().is_ok()
        && let Ok(_held) = acquire(&dir.join(PARENT_LOCK), true, true)
        && guard.finish_read().is_ok()
        && check_held(&dir.join(PARENT_LOCK), Some(&_held)).is_ok()
    {
        config_files::cleanup_incomplete(dir);
    }
}

fn private_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [PROFILES_FILE, SUBSCRIPTIONS_STATE_FILE, LOCK, TXN, "update-check.json"]
        .contains(&lower.as_str())
        || lower.ends_with(".tmp.json")
        || lower.starts_with(".ref-subscriptions.")
}

/// Safe for use by the list view before opening unselected profiles.
pub(crate) fn check_path(path: &Path) -> Result<()> {
    let parent = path.parent().ok_or_else(unavailable)?;
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(unavailable)?;
    require(!private_name(name))?;
    #[cfg(windows)]
    for component in path.components() {
        if let std::path::Component::Normal(part) = component {
            let part = part.to_str().ok_or_else(unavailable)?;
            require(!part.contains(':') && !part.ends_with([' ', '.']))?;
        }
    }
    directory(parent, false)?;
    if let Some(file) = open(path, false)? {
        file_id(&file, false)?;
        let real = dunce::canonicalize(path).map_err(|_| unavailable())?;
        let actual = real.file_name().and_then(|n| n.to_str()).ok_or_else(unavailable)?;
        require(!private_name(actual))?;
    }
    Ok(())
}

fn canonical(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path).map_err(|_| unavailable())?;
    let mut root = absolute.as_path();
    let mut tail = Vec::new();
    while metadata(root)?.is_none() {
        let name = root.file_name().ok_or_else(unavailable)?;
        #[cfg(windows)]
        {
            let name = name.to_str().ok_or_else(unavailable)?;
            require(!name.contains(':') && !name.ends_with([' ', '.']))?;
            // A missing short-name spelling can acquire a different long
            // identity on creation. Do not use it as a stable destination.
            require(!name.split('~').skip(1).any(|s| s.starts_with(|c: char| c.is_ascii_digit())))?;
        }
        tail.push(name);
        root = root.parent().ok_or_else(unavailable)?;
    }
    let mut real = dunce::canonicalize(root).map_err(|_| unavailable())?;
    real.extend(tail.into_iter().rev());
    Ok(real)
}

fn check_target(dir: &Path, target: &ResolvedProfile) -> Result<()> {
    check_path(&target.path)?;
    let root = canonical(dir)?;
    let path = canonical(&target.path)?;
    if let Ok(relative) = path.strip_prefix(root) {
        for part in relative {
            let name = part.to_str().ok_or_else(unavailable)?;
            require(!private_name(name))?;
            require(!matches!(
                name.to_ascii_lowercase().as_str(),
                "opencode.json" | "opencode.jsonc" | "config.json"
            ))?;
        }
    }
    Ok(())
}

// Only infer case rules for a directory that already exists. In particular
// Linux ext4/f2fs may opt individual directories into Unicode case folding.
#[cfg(target_os = "linux")]
fn case_sensitive(parent: &Path) -> Result<bool> {
    use std::os::fd::AsRawFd;
    let dir = directory_handle(parent)?;
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: fstatfs initializes info on success. GETFLAGS writes a flag
    // word to the supplied, aligned, writable buffer.
    let kind = unsafe {
        require(libc::fstatfs(dir.as_raw_fd(), info.as_mut_ptr()) == 0)?;
        info.assume_init().f_type as u32
    };
    if [libc::TMPFS_MAGIC as u32, libc::BTRFS_SUPER_MAGIC as u32].contains(&kind) {
        return Ok(true);
    }
    require([
        libc::EXT4_SUPER_MAGIC as u32,
        libc::F2FS_SUPER_MAGIC as u32,
        libc::OVERLAYFS_SUPER_MAGIC as u32,
    ].contains(&kind))?;
    let mut flags: libc::c_long = 0;
    // SAFETY: the directory handle is live and flags is writable.
    require(unsafe { libc::ioctl(dir.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) } == 0)?;
    const FS_CASEFOLD_FL: libc::c_long = 0x4000_0000;
    Ok(flags & FS_CASEFOLD_FL == 0)
}

#[cfg(target_os = "macos")]
fn case_sensitive(parent: &Path) -> Result<bool> {
    use std::os::fd::AsRawFd;
    let dir = directory_handle(parent)?;
    // SAFETY: query a supported selector on a live directory.
    let value = unsafe { libc::fpathconf(dir.as_raw_fd(), libc::_PC_CASE_SENSITIVE) };
    require(value >= 0)?;
    Ok(value != 0)
}

#[cfg(windows)]
fn case_sensitive(parent: &Path) -> Result<bool> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_CASE_SENSITIVE_INFO, FileCaseSensitiveInfo, GetFileInformationByHandleEx,
    };
    let dir = directory_handle(parent)?;
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // SAFETY: the buffer matches the requested class and the handle is live.
    require(unsafe {
        GetFileInformationByHandleEx(dir.as_raw_handle(), FileCaseSensitiveInfo,
            (&raw mut info).cast(), size_of::<FILE_CASE_SENSITIVE_INFO>() as u32)
    } != 0)?;
    Ok(info.Flags & 1 != 0)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn case_sensitive(_: &Path) -> Result<bool> {
    Err(unavailable())
}

fn same_missing(parent: &Path, a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> Result<bool> {
    if a == b {
        return Ok(true);
    }
    if a.is_ascii() && b.is_ascii() {
        return Ok(a.eq_ignore_ascii_case(b) && !case_sensitive(parent)?);
    }
    // A case-sensitive Darwin volume can still normalize filenames. Do
    // not approximate normalization or the kernel's Unicode folding tables.
    if cfg!(target_os = "linux") && case_sensitive(parent)? {
        return Ok(false);
    }
    Err(unavailable())
}

// Existing files are compared by opened identity. Canonicalize only the
// existing prefix of an absent path; never fold two distinct Linux names.
fn same_path(a: &Path, b: &Path) -> Result<bool> {
    if a == b {
        return Ok(true);
    }
    match (open(a, false)?, open(b, false)?) {
        (Some(x), Some(y)) => Ok(file_id(&x, false)? == file_id(&y, false)?),
        (None, None) => {
            let (left, id) = nearest_parent(a)?;
            let (right, other) = nearest_parent(b)?;
            if id != other {
                return Ok(false);
            }
            let a = canonical(a)?;
            let b = canonical(b)?;
            let a = a.strip_prefix(&left).map_err(|_| unavailable())?;
            let b = b.strip_prefix(&right).map_err(|_| unavailable())?;
            if a.iter().count() != b.iter().count() {
                return Ok(false);
            }
            for (i, (a, b)) in a.iter().zip(b.iter()).enumerate() {
                if a == b {
                    continue;
                }
                if i != 0 {
                    // An absent directory may acquire different rules.
                    require(a.is_ascii() && b.is_ascii() && !a.eq_ignore_ascii_case(b))?;
                    return Ok(false);
                }
                if !same_missing(&left, a, b)? {
                    return Ok(false);
                }
            }
            require(directory_id(&left)? == id && directory_id(&right)? == id)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn bound(
    dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    target: &ResolvedProfile,
) -> Result<Option<SubscriptionSpec>> {
    let mut found = None;
    if metadata(&target.path)?.is_none() {
        for raw in manifest.files.iter().chain(manifest.active.iter()) {
            let Ok(other) = resolve_profile(dir, home, raw) else { continue };
            if other.path != target.path && other.state_key != target.state_key
                && check_path(&other.path).is_ok() && metadata(&other.path)?.is_none()
            {
                require(!same_path(&other.path, &target.path)?)?;
            }
        }
    }
    for spec in &manifest.subscriptions {
        let Ok(other) = resolve_profile(dir, home, &spec.file) else { continue };
        if other.state_key != target.state_key && other.path != target.path {
            // A symlink or other forbidden entry cannot itself be the checked
            // regular target. Never follow it while inspecting another item.
            if check_path(&other.path).is_err() {
                // A forbidden *existing* component cannot be the regular
                // target. Do not suppress uncertainty about a missing name.
                let parent = other.path.parent().ok_or_else(unavailable)?;
                if directory(parent, false).is_err()
                    || fs::symlink_metadata(&other.path).is_ok()
                {
                    continue;
                }
                return Err(unavailable());
            }
            if !same_path(&other.path, &target.path)? {
                continue;
            }
        }
        require(found.is_none() && other.state_key == target.state_key)?;
        found = Some(spec.clone());
    }
    Ok(found)
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| unavailable())
}

// Serialize binary images as bounded strings, not JSON arrays of individual
// bytes. Even invalid UTF-8 in a preexisting local profile must round trip.
mod binary {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        STANDARD.decode(<&str>::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    id: FileId,
    #[serde(with = "binary")]
    bytes: Vec<u8>,
}

type Stamp = Option<(FileId, String)>;

fn stamp(image: &Option<Image>) -> Stamp {
    image.as_ref().map(|i| (i.id, sha256(&i.bytes)))
}

fn read(path: &Path, max: usize, private: bool) -> Result<Option<Image>> {
    let Some(file) = open(path, false)? else { return Ok(None) };
    let id = file_id(&file, private)?;
    let len = file.metadata().map_err(|_| unavailable())?.len();
    require(len <= max as u64)?;
    let mut bytes = Vec::new();
    #[cfg(all(test, target_os = "linux"))]
    let _timing = migration_probe::span(Mp::Read, len as usize);
    file.take((max as u64).saturating_add(1)).read_to_end(&mut bytes).map_err(|_| unavailable())?;
    require(bytes.len() as u64 == len)?;
    Ok(Some(Image { id, bytes }))
}

fn manifest(image: &Option<Image>) -> Result<ProfileManifest> {
    let Some(img) = image else { return Ok(ProfileManifest::default()) };
    let raw = std::str::from_utf8(&img.bytes).map_err(|_| unavailable())?;
    let m = ref_config::parse_profiles_manifest(raw).map_err(|_| unavailable())?;
    require(m.subscriptions.len() <= 1024)?;
    Ok(m)
}

type Table = BTreeMap<String, Box<RawValue>>;

// Never treat a damaged table as empty. Keep unrecognized entries intact
// when committing a different, valid entry. Duplicate keys are ambiguous.
fn table(image: &Option<Image>) -> Result<Table> {
    use serde::de::{Error, MapAccess, Visitor};
    use serde::Deserializer;
    struct Rows;
    impl<'de> Visitor<'de> for Rows {
        type Value = Table;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("subscription states")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Table, A::Error> {
            let mut states = Table::new();
            while let Some(key) = map.next_key::<String>()? {
                if states.len() >= 4096 || states.contains_key(&key) {
                    return Err(A::Error::custom("invalid state table"));
                }
                states.insert(key, map.next_value()?);
            }
            Ok(states)
        }
    }
    let Some(img) = image else { return Ok(Table::new()) };
    #[cfg(all(test, target_os = "linux"))]
    let _timing = migration_probe::span(Mp::TableParse, img.bytes.len());
    let mut reader = serde_json::Deserializer::from_slice(&img.bytes);
    let rows = reader.deserialize_map(Rows).map_err(|_| unavailable())?;
    reader.end().map_err(|_| unavailable())?;
    Ok(rows)
}

fn legacy(row: &RawValue) -> bool {
    // A pre-v8 row may contain only the old fields. In particular a missing
    // record under a version sentinel must never bootstrap a new baseline.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Legacy {
        #[serde(rename = "last_checked_at")]
        _checked: Option<i64>,
        #[serde(rename = "last_updated_at")]
        _updated: Option<i64>,
        #[serde(rename = "etag")]
        _etag: Option<String>,
        #[serde(rename = "last_modified")]
        _modified: Option<String>,
        #[serde(rename = "last_error")]
        _error: Option<String>,
        #[serde(rename = "content_sha256")]
        _digest: Option<String>,
    }
    row.get().len() <= MAX_ITEM && serde_json::from_str::<Legacy>(row.get()).is_ok()
}

fn decode(row: &RawValue) -> Option<SubscriptionState> {
    if row.get().len() > MAX_ITEM {
        return None;
    }
    let state: SubscriptionState = serde_json::from_str(row.get()).ok()?;
    match state.schema {
        0 if legacy(row) => Some(state),
        VERSION if state.record.as_ref()?.schema == VERSION => Some(state),
        _ => None,
    }
}

pub(crate) fn read_states(dir: &Path) -> Result<BTreeMap<String, SubscriptionState>> {
    check_root(dir)?;
    let image = read(&dir.join(SUBSCRIPTIONS_STATE_FILE), MAX_STATES, true)?;
    Ok(table(&image)?.into_iter().filter_map(|(k, v)| decode(&v).map(|s| (k, s))).collect())
}

fn validate_record(record: &Record, state: &SubscriptionState, spec: &SubscriptionSpec, key: &str) -> Result<()> {
    require(record.schema == VERSION && state.schema == VERSION)?;
    require(record.binding.len() == 32 && record.revision.len() == 32)?;
    require(record.source_sha256 == sha256(spec.url.as_bytes()))?;
    require(record.base.len() <= 2 * MIB && encode(&record.patch)?.len() <= 4 * MIB)?;
    require(state.content_sha256.as_deref() == Some(sha256(record.base.as_bytes()).as_str()))?;
    let mut check = record.clone();
    check.reseal(key, spec)?;
    require(check.seal == record.seal)?;
    require(record.patch.0.len() <= 4096)?;
    let mut ids = HashSet::new();
    for op in &record.patch.0 {
        let id = op.id.as_deref().ok_or_else(unavailable)?;
        require(!id.is_empty() && id.len() <= 128 && ids.insert(id))?;
    }
    if let Some(c) = &record.candidate {
        require(c.raw.len() <= 2 * MIB && c.sha256 == sha256(c.raw.as_bytes()))?;
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::ParseBase, c.raw.len());
        patch::parse(&c.raw).map_err(|_| unavailable())?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        for id in &record.blocked {
            require(ids.remove(id.as_str()))?;
        }
    } else {
        require(record.blocked.is_empty() && !record.trust_required)?;
    }
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::ParseBase, record.base.len());
    let base = patch::parse(&record.base).map_err(|_| unavailable())?;
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::Apply, record.base.len());
    let result = patch::apply(&base, &record.patch).map_err(|_| unavailable())?;
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    require(result.raw.len() <= 4 * MIB && sha256(result.raw.as_bytes()) == record.effective_sha256)
}

fn inspect(snap: &Snapshot, spec: &SubscriptionSpec, row: Option<&RawValue>) -> EditStatus {
    let Some(state) = &snap.state else {
        return if row.is_some() || snap.state_stamp.is_none() {
            EditStatus::Damaged
        } else {
            EditStatus::BaselineMissing
        };
    };
    let Some(r) = &state.record else {
        let digest = snap.effective.as_deref().map(sha256);
        return if state.content_sha256.is_some() && state.content_sha256 != digest {
            EditStatus::Drift
        } else {
            EditStatus::BaselineMissing
        };
    };
    if validate_record(r, state, spec, &snap.target.state_key).is_err() {
        EditStatus::Damaged
    } else if snap.effective.as_ref().is_none_or(|e| sha256(e) != r.effective_sha256) {
        EditStatus::Drift
    } else if r.trust_required {
        EditStatus::TrustRequired
    } else if r.candidate.is_some() {
        EditStatus::Conflict
    } else {
        EditStatus::Ready
    }
}

pub(crate) fn snapshot(guard: &StoreGuard, home: Option<&Path>, file: &str) -> Result<Snapshot> {
    let dir = &guard.dir;
    guard.check_read()?;
    let target = resolve_profile(dir, home, file)?;
    check_target(dir, &target)?;
    guard.created_parent(&target.path)?;
    let parent = nearest_parent(&target.path)?;
    guard.observe_parent(&target.path)?;
    let manifest_image = read(&dir.join(PROFILES_FILE), MAX_MANIFEST, false)?;
    let manifest = manifest(&manifest_image)?;
    let spec = bound(dir, home, &manifest, &target)?;
    let limit = if spec.is_some() { MAX_LOCAL } else { usize::MAX };
    let effective = read(&target.path, limit, false)?;
    if spec.is_none() && effective.is_none() && manifest.active.is_none() {
        // The inverse of looking up a missing default against the bindings:
        // an unbound create must not claim the fallback under a case alias.
        let leaf = target.path.file_name().ok_or_else(unavailable)?;
        for name in ["ref.json", "ref.jsonc"] {
            let default = std::ffi::OsStr::new(name);
            if leaf != default && leaf.eq_ignore_ascii_case(default) {
                require(!same_path(&target.path, &dir.join(name))?)?;
            }
        }
    }
    let image = stamp(&effective);
    let seen = Observation {
        parent,
        len: effective.as_ref().map_or(0, |i| i.bytes.len()),
        attributes: attributes(&target.path, &image)?,
        image,
    };
    let (state_stamp, row) = if spec.is_some() {
        read(&dir.join(SUBSCRIPTIONS_STATE_FILE), MAX_STATES, true)
            .and_then(|image| {
                let mut rows = table(&image)?;
                Ok((Some(stamp(&image)), rows.remove(&target.state_key)))
            })
            .unwrap_or_default()
    } else {
        (None, None)
    };
    let mut snap = Snapshot {
        file: target.display_file.clone(),
        revision: String::new(),
        spec,
        state: row.as_deref().and_then(decode),
        identity: effective.as_ref().map(|i| i.id),
        effective: effective.map(|i| i.bytes),
        manifest_stamp: stamp(&manifest_image),
        manifest,
        target,
        home: home.map(Path::to_owned),
        state_stamp,
        status: None,
    };
    if let Some(spec) = &snap.spec {
        let status = inspect(&snap, spec, row.as_deref());
        // Even a damaged or legacy binding needs an opaque CAS value for
        // explicit unlink. A restart invalidates these exceptional tokens.
        static SALT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let nonce = match status {
            EditStatus::Damaged | EditStatus::BaselineMissing | EditStatus::Drift => {
                let digest = row.as_ref().map(|r| sha256(r.get().as_bytes()));
                encode(&(SALT.get_or_init(token), digest, &snap.manifest_stamp))?
            }
            _ => encode(&snap.record().ok_or_else(unavailable)?.revision)?,
        };
        snap.revision = sha256(&encode(&(
            sha256(&nonce),
            &snap.target.state_key,
            spec,
            snap.identity,
            snap.effective.as_deref().map(sha256),
        ))?);
        snap.status = Some(status);
    }
    guard.check_read()?;
    if nearest_parent(&snap.target.path)? != seen.parent {
        return Err(stale());
    }
    let mut reads = guard.reads.borrow_mut();
    if reads.profiles.as_ref().is_some_and(|s| s != &snap.manifest_stamp)
        || reads.files.get(&snap.target.path).is_some_and(|old| old != &seen)
        || (snap.spec.is_some() && reads.states.is_some() && reads.states != snap.state_stamp)
    {
        return Err(stale());
    }
    reads.profiles = Some(snap.manifest_stamp.clone());
    if snap.spec.is_some() {
        reads.states = snap.state_stamp.clone();
    }
    reads.files.insert(snap.target.path.clone(), seen);
    drop(reads);
    if guard.preview {
        guard.finish_read()?;
    }
    Ok(snap)
}

pub(crate) fn migrate(snap: &Snapshot) -> Result<Record> {
    let spec = snap.spec.as_ref().ok_or_else(unavailable)?;
    let state = snap.state.as_ref().ok_or_else(unavailable)?;
    require(state.schema == 0 && state.record.is_none() && state.fetch_seq == 0)?;
    let bytes = snap.effective.as_deref().ok_or_else(unavailable)?;
    require(bytes.len() <= 2 * MIB && state.content_sha256.as_ref() == Some(&sha256(bytes)))?;
    let raw = std::str::from_utf8(bytes).map_err(|_| unavailable())?;
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::ParseBase, raw.len());
    patch::parse(raw).map_err(|_| unavailable())?;
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    Ok(Record::new(&spec.url, raw.to_owned()))
}

// A transaction can only affect one resolved profile and the two fixed tables.
// No destination or temporary path is ever taken verbatim from a journal.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    committed: bool,
    file: String,
    location: String,
    slots: [Slot; 3],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    old: Option<Image>,
    new: Option<Image>,
}

// A v1 image cannot restore arbitrary permissions. Admit only the single
// protection we can reproduce on every forward and rollback stage. Verify
// actual write access as well: deletion/rename permission is not enough.
fn check_writable(path: &Path) -> Result<Option<FileId>> {
    let Some(file) = open(path, true)? else { return Ok(None) };
    let id = file_id(&file, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().map_err(|_| unavailable())?;
        let parent = metadata(path.parent().ok_or_else(unavailable)?)?.ok_or_else(unavailable)?;
        let gid = if cfg!(target_os = "macos") || parent.mode() & 0o2000 != 0 {
            parent.gid()
        } else {
            // SAFETY: getegid has no preconditions.
            unsafe { libc::getegid() }
        };
        require(meta.mode() & 0o7777 == 0o600 && meta.gid() == gid)?;
    }
    #[cfg(windows)]
    require(!file.metadata().map_err(|_| unavailable())?.permissions().readonly())?;
    check_acl(&file)?;
    Ok(Some(id))
}

#[cfg(target_os = "linux")]
fn check_acl(file: &File) -> Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: query the required size only; no output buffer is accessed.
    let size = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            c"system.posix_acl_access".as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    require(size == -1 && matches!(
        io::Error::last_os_error().raw_os_error(),
        Some(libc::ENODATA | libc::ENOTSUP)
    ))
}

#[cfg(target_os = "macos")]
fn check_acl(file: &File) -> Result<()> {
    use std::os::fd::AsRawFd;
    use std::ffi::c_void;
    unsafe extern "C" {
        fn acl_get_fd(fd: i32) -> *mut c_void;
        fn acl_get_entry(acl: *mut c_void, index: i32, entry: *mut *mut c_void) -> i32;
        fn acl_free(acl: *mut c_void) -> i32;
    }
    // SAFETY: the returned ACL is owned until acl_free; Darwin's
    // ACL_FIRST_ENTRY is zero and an empty list reports EINVAL.
    unsafe {
        let acl = acl_get_fd(file.as_raw_fd());
        if acl.is_null() {
            return require(io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT));
        }
        let mut entry = std::ptr::null_mut();
        let empty = acl_get_entry(acl, 0, &mut entry) == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL);
        require(acl_free(acl) == 0 && empty)
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn check_acl(_: &File) -> Result<()> {
    Err(unavailable())
}

#[cfg(windows)]
fn check_acl(file: &File) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidA, GetSecurityInfo, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
        GetSecurityDescriptorControl, IsValidAcl, OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;

    let expected = crate::update::user_dacl().map_err(|_| unavailable())?;
    let mut descriptor = null_mut();
    let mut owner = null_mut();
    let mut acl = null_mut();
    // SAFETY: GetSecurityInfo owns the returned owner and ACL through
    // descriptor. Both allocations are released after their final uses.
    unsafe {
        require(GetSecurityInfo(
            file.as_raw_handle(), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner, null_mut(), &mut acl, null_mut(), &mut descriptor,
        ) == 0)?;
        let result = (|| {
            let mut control = 0;
            let mut revision = 0;
            require(GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0)?;
            require(control & SE_DACL_PROTECTED != 0)?;
            require(!owner.is_null() && !acl.is_null() && IsValidAcl(acl) != 0 && (*acl).AceCount == 1)?;
            let mut entry = null_mut();
            require(GetAce(acl, 0, &mut entry) != 0)?;
            let header = &*entry.cast::<ACE_HEADER>();
            require(u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE
                && header.AceFlags == 0 && usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>())?;
            let ace = entry.cast::<ACCESS_ALLOWED_ACE>();
            require((*ace).Mask == FILE_ALL_ACCESS && EqualSid(owner, (&raw mut (*ace).SidStart).cast()) != 0)?;
            let mut sid = null_mut();
            require(ConvertSidToStringSidA(owner, &mut sid) != 0)?;
            let text = std::ffi::CStr::from_ptr(sid.cast()).to_string_lossy();
            let matches = format!("D:P(A;;GA;;;{text})\0").as_bytes() == expected.as_slice();
            LocalFree(sid.cast());
            require(matches)
        })();
        LocalFree(descriptor);
        result
    }
}

fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(test)]
    before_sync(path)?;
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::DirSync, 0);
    #[cfg(unix)]
    File::open(path.parent().ok_or_else(unavailable)?)
        .and_then(|d| d.sync_all())
        .map_err(|_| unavailable())?;
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    // Windows renames use MOVEFILE_WRITE_THROUGH. This is NOT a durability
    // guarantee for remove_file; v1 cannot prove power-loss safe deletion.
    #[cfg(windows)]
    let _ = path;
    boundary();
    Ok(())
}

#[cfg(windows)]
fn replace(source: &Path, target: &Path, existing: bool) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let source = wide(source).map_err(|_| unavailable())?;
    let target = wide(target).map_err(|_| unavailable())?;
    let flags = MOVEFILE_WRITE_THROUGH | if existing { MOVEFILE_REPLACE_EXISTING } else { 0 };
    // SAFETY: both paths are NUL terminated and live until the call returns.
    require(unsafe {
        MoveFileExW(source.as_ptr(), target.as_ptr(), flags) != 0
    })
}

#[cfg(unix)]
fn replace(source: &Path, target: &Path, existing: bool) -> Result<()> {
    if !existing {
        use std::os::unix::ffi::OsStrExt;
        let name = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| unavailable());
        let source = name(source)?;
        let target = name(target)?;
        // SAFETY: both paths are live NUL-terminated names. Do not fall
        // back to a clobbering rename if the filesystem lacks support.
        #[cfg(target_os = "linux")]
        return require(unsafe {
            libc::syscall(
                libc::SYS_renameat2, libc::AT_FDCWD, source.as_ptr(),
                libc::AT_FDCWD, target.as_ptr(), libc::RENAME_NOREPLACE,
            ) == 0
        });
        #[cfg(target_os = "macos")]
        return require(unsafe {
            libc::renamex_np(source.as_ptr(), target.as_ptr(), libc::RENAME_EXCL) == 0
        });
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err(unavailable());
    }
    fs::rename(source, target).map_err(|_| unavailable())
}

// An unpublished scratch file is not a recovery instruction. Remove it only
// while it still names the exact object this call created.
struct Stage {
    path: PathBuf,
    id: FileId,
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Ok(Some(f)) = open(&self.path, false)
            && file_id(&f, true).ok() == Some(self.id)
        {
            drop(f);
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Stage {
    fn write(target: &Path, bytes: &[u8]) -> Result<Self> {
        let parent = target.parent().ok_or_else(unavailable)?;
        directory(parent, false)?;
        check_parent(parent)?;
        let path = target.with_file_name(format!(".ref-subscriptions.{}", token()));
        let mut file = create_private(&path).map_err(|_| unavailable())?;
        let stage = Self { path, id: file_id(&file, true)? };
        check_acl(&file)?;
        boundary();
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::Write, bytes.len());
        file.write_all(bytes).map_err(|_| unavailable())?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        boundary();
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::FileSync, bytes.len());
        file.sync_all().map_err(|_| unavailable())?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        boundary();
        drop(file);
        require(check_writable(&stage.path)? == Some(stage.id))?;
        Ok(stage)
    }

    fn verify(&self, target: &Path, bytes: &[u8]) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let _timing = migration_probe::span(Mp::StageCheck, bytes.len());
        let parent = target.parent().ok_or_else(unavailable)?;
        directory(parent, false)?;
        check_parent(parent)?;
        let check = read(&self.path, bytes.len(), true)?.ok_or_else(unavailable)?;
        require(check.id == self.id && check.bytes == bytes)?;
        require(check_writable(&self.path)? == Some(self.id))?;
        #[cfg(test)]
        SWAP_AFTER_VERIFY.with(|swap| {
            if swap.borrow().as_deref() == Some(target) {
                swap.take();
                let old = target.with_extension("previous");
                fs::rename(target, &old).unwrap();
                create_private(target).unwrap().write_all(&fs::read(old).unwrap()).unwrap();
            }
        });
        boundary();
        Ok(())
    }

    fn publish(&self, target: &Path, existing: bool) -> Result<()> {
        replace(&self.path, target, existing)?;
        boundary();
        sync_parent(target)
    }
}

impl Slot {
    fn stage(path: &Path, old: Option<Image>, next: Option<Vec<u8>>) -> Result<(Self, Option<Stage>)> {
        let Some(bytes) = next else { return Ok((Self { old, new: None }, None)) };
        let (id, stage) = match &old {
            Some(img) if img.bytes == bytes => (img.id, None),
            _ => {
                let stage = Stage::write(path, &bytes)?;
                (stage.id, Some(stage))
            }
        };
        Ok((Self { old, new: Some(Image { id, bytes }) }, stage))
    }

    fn side(&self, forward: bool) -> &Option<Image> {
        if forward { &self.new } else { &self.old }
    }

    fn preflight(&self, path: &Path) -> Result<()> {
        if self.old != self.new {
            let parent = path.parent().ok_or_else(unavailable)?;
            directory(parent, false)?;
            check_parent(parent)?;
            check_writable(path)?;
        }
        Ok(())
    }

    fn current(&self, path: &Path, index: usize) -> Result<Option<Image>> {
        let image = read(path, LIMITS[index], index == 1)?;
        if self.old != self.new {
            require(check_writable(path)? == image.as_ref().map(|i| i.id))?;
        }
        Ok(image)
    }

    fn install(&self, path: &Path, index: usize, forward: bool, stage: Option<&Stage>) -> Result<()> {
        let desired = self.side(forward);
        self.preflight(path)?;
        if let (Some(stage), Some(image)) = (stage, desired) {
            require(stage.id == image.id)?;
            stage.verify(path, &image.bytes)?;
        }
        // Do not read the (potentially large) scratch file between this
        // destination CAS and rename/unlink.
        let current = self.current(path, index)?;
        if &current == desired {
            return Ok(());
        }
        if &current != self.side(!forward) {
            return Err(stale());
        }
        if desired.is_some() {
            stage.ok_or_else(unavailable)?.publish(path, current.is_some())?;
        } else {
            fs::remove_file(path).map_err(|_| unavailable())?;
            boundary();
            sync_parent(path)?;
        }
        require(&self.current(path, index)? == desired)
    }
}

fn paths(dir: &Path, target: &ResolvedProfile) -> [PathBuf; 3] {
    [target.path.clone(), dir.join(SUBSCRIPTIONS_STATE_FILE), dir.join(PROFILES_FILE)]
}

fn location(dir: &Path, target: &ResolvedProfile) -> Result<String> {
    Ok(sha256(&encode(&(canonical(dir)?, canonical(&target.path)?))?))
}

fn check_held(path: &Path, held: Option<&File>) -> Result<()> {
    match (held, open(path, false)?) {
        (None, None) => Ok(()),
        (Some(a), Some(b)) if file_id(a, true)? == file_id(&b, true)? => Ok(()),
        _ => Err(stale()),
    }
}

fn check_publisher(target: &ResolvedProfile, held: Option<&File>) -> Result<()> {
    let parent = target.path.parent().ok_or_else(unavailable)?;
    directory(parent, false)?;
    if held.is_none() && metadata(parent)?.is_some() && !readonly_parent(parent)? {
        return Err(stale());
    }
    check_held(&parent.join(PARENT_LOCK), held)
}

#[cfg(unix)]
fn readonly_parent(parent: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    use std::os::fd::AsRawFd;
    check_parent(parent)?;
    let dir = directory_handle(parent)?;
    let meta = dir.metadata().map_err(|_| unavailable())?;
    // SAFETY: geteuid has no preconditions. faccessat uses the actual
    // directory handle and effective credentials (including capabilities).
    if meta.mode() & 0o222 != 0 || unsafe { libc::geteuid() } == 0 {
        return Ok(false);
    }
    Ok(unsafe { libc::faccessat(dir.as_raw_fd(), c".".as_ptr(), libc::W_OK, libc::AT_EACCESS) } < 0
        && matches!(io::Error::last_os_error().raw_os_error(), Some(libc::EACCES | libc::EROFS)))
}

#[cfg(windows)]
fn readonly_parent(_: &Path) -> Result<bool> {
    Ok(false)
}

fn parent_file(
    dir: &Path, exclusive: bool, stable: bool, create: bool, until: Instant,
) -> Result<Option<File>> {
    let lock = dir.join(PARENT_LOCK);
    if exclusive {
        check_parent(dir)?;
    }
    if metadata(&lock)?.is_some() {
        return acquire_until(&lock, false, exclusive, until).map(Some);
    }
    if !exclusive && (!stable || readonly_parent(dir)?) {
        return Ok(None);
    }
    require(create)?;
    check_parent(dir)?;
    acquire_until(&lock, true, exclusive, until).map(Some)
}

// A state-only transaction also relies on E remaining unchanged. Never
// create a missing target directory just to unlink a missing binding.
fn publisher(target: &ResolvedProfile, changing: bool, create: bool) -> Result<Option<File>> {
    let parent = target.path.parent().ok_or_else(unavailable)?;
    directory(parent, changing && create)?;
    if !changing && metadata(parent)?.is_none() {
        return Ok(None);
    }
    let held = parent_file(parent, changing, true, create, Instant::now() + Duration::from_secs(3))?;
    if changing {
        check_writable(&target.path)?;
    }
    Ok(held)
}

impl Journal {
    fn load(dir: &Path) -> Result<Option<(Self, Stamp)>> {
        let image = read(&dir.join(TXN), MAX_LOG, true)?;
        require(check_writable(&dir.join(TXN))? == image.as_ref().map(|i| i.id))?;
        let Some(img) = image.as_ref() else { return Ok(None) };
        let (digest, json) = img.bytes.split_at_checked(32).ok_or_else(unavailable)?;
        require(digest == &Sha256::digest(json)[..])?;
        let txn: Self = serde_json::from_slice(json).map_err(|_| unavailable())?;
        require(txn.version == VERSION)?;
        Ok(Some((txn, stamp(&image))))
    }

    fn publish(&self, dir: &Path, previous: &Stamp) -> Result<Stamp> {
        let path = dir.join(TXN);
        let mut bytes = vec![0; 32];
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::LogEncode, 0);
        serde_json::to_writer(&mut bytes, self).map_err(|_| unavailable())?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        #[cfg(all(test, target_os = "linux"))]
        migration_probe::mark(Mp::LogBytes, bytes.len());
        require(bytes.len() <= MAX_LOG)?;
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::DigestBody, bytes.len() - 32);
        let digest = Sha256::digest(&bytes[32..]);
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        bytes[..32].copy_from_slice(&digest);
        let stage = Stage::write(&path, &bytes)?;
        stage.verify(&path, &bytes)?;
        Self::check_decision(dir, previous)?;
        stage.publish(&path, previous.is_some())?;
        let expected = Some((stage.id, sha256(&bytes)));
        Self::check_decision(dir, &expected)?;
        Ok(expected)
    }

    fn check_decision(dir: &Path, expected: &Stamp) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let _timing = migration_probe::span(Mp::DecisionCheck, 0);
        directory(dir, false)?;
        check_parent(dir)?;
        let path = dir.join(TXN);
        require(&stamp(&read(&path, MAX_LOG, true)?) == expected)?;
        require(check_writable(&path)? == expected.as_ref().map(|(id, _)| *id))
    }

    fn clean(dir: &Path, expected: &Stamp) -> Result<()> {
        let path = dir.join(TXN);
        require(expected.is_some())?;
        Self::check_decision(dir, expected)?;
        #[cfg(test)]
        pause_at("cleanup", dir);
        fs::remove_file(&path).map_err(|_| unavailable())?;
        boundary();
        sync_parent(&path)?;
        #[cfg(test)]
        pause_at("clean", dir);
        require(metadata(&path)?.is_none())
    }

    fn order(&self, forward: bool) -> [usize; 3] {
        if self.slots[0].side(forward).is_none() { [2, 1, 0] } else { [0, 1, 2] }
    }

    fn verify(&self, paths: &[PathBuf; 3], forward: bool) -> Result<()> {
        for (i, path) in paths.iter().enumerate() {
            let slot = &self.slots[i];
            slot.preflight(path)?;
            require(&slot.current(path, i)? == slot.side(forward))?;
        }
        Ok(())
    }

    fn validate(&self, dir: &Path, home: Option<&Path>, target: &ResolvedProfile) -> Result<()> {
        check_target(dir, target)?;
        require(self.location == location(dir, target)?)?;
        for (i, slot) in self.slots.iter().enumerate() {
            for image in [&slot.old, &slot.new].into_iter().flatten() {
                require(image.bytes.len() <= LIMITS[i])?;
            }
        }
        let mut registered = false;
        for forward in [false, true] {
            let m = manifest(self.slots[2].side(forward))?;
            let binding = bound(dir, home, &m, target)?;
            let mut rows = table(self.slots[1].side(forward))?;
            if let Some(spec) = binding {
                registered = true;
                if forward {
                    let row = rows.remove(&target.state_key).ok_or_else(unavailable)?;
                    let state = decode(&row).ok_or_else(unavailable)?;
                    let record = state.record.as_ref().ok_or_else(unavailable)?;
                    validate_record(record, &state, &spec, &target.state_key)?;
                    let e = self.slots[0].new.as_ref().ok_or_else(unavailable)?;
                    require(sha256(&e.bytes) == record.effective_sha256)?;
                }
            }
            registered |= m.files.iter().chain(m.active.iter()).any(|raw| {
                resolve_profile(dir, home, raw).is_ok_and(|r| r.state_key == target.state_key)
            });
        }
        if target.is_external && self.slots[0].new != self.slots[0].old {
            require(registered && self.slots[0].new.is_some())?;
        }
        Ok(())
    }

    fn replay(self, guard: &StoreGuard, home: Option<&Path>, saved: Stamp) -> Result<()> {
        let target = resolve_profile(&guard.dir, home, &self.file)?;
        self.validate(&guard.dir, home, &target)?;
        let parent = nearest_parent(&target.path)?;
        let held = publisher(&target, self.slots[0].old != self.slots[0].new, false)?;
        require(nearest_parent(&target.path)? == parent)?;
        self.repair(guard, &target, held.as_ref(), saved)
    }

    fn repair(
        mut self,
        guard: &StoreGuard,
        target: &ResolvedProfile,
        held: Option<&File>,
        mut saved: Stamp,
    ) -> Result<()> {
        let dir = &guard.dir;
        let paths = paths(dir, target);
        let parent = nearest_parent(&target.path)?;
        let unchanged = if self.slots[0].old == self.slots[0].new {
            Some(attributes(&target.path, &stamp(&self.slots[0].old))?)
        } else {
            None
        };
        guard.check_lock()?;
        check_publisher(target, held)?;
        Self::check_decision(dir, &saved)?;
        // Validate ALL destinations before making even the first repair.
        for (i, path) in paths.iter().enumerate() {
            self.slots[i].preflight(path)?;
            let current = self.slots[i].current(path, i)?;
            require(current == self.slots[i].old || current == self.slots[i].new)?;
            // v1 records no protection. In particular, after a delete
            // there is no surviving object to compare with a replacement
            // Stage. The current setgid parent is not evidence of old gid.
            require(current.is_some() || self.slots[i].side(self.committed).is_none())?;
        }
        let forward = self.committed;
        for i in self.order(forward) {
            let path = &paths[i];
            guard.check_lock()?;
            check_publisher(target, held)?;
            require(nearest_parent(&target.path)? == parent)?;
            let current = self.slots[i].current(path, i)?;
            if &current == self.slots[i].side(forward) {
                continue;
            }
            require(&current == self.slots[i].side(!forward))?;
            let desired = if forward { &mut self.slots[i].new } else { &mut self.slots[i].old };
            let mut stage = None;
            if let Some(image) = desired {
                let tmp = Stage::write(path, &image.bytes)?;
                // Publish the identity of the repair *before* replacing the
                // destination, so a second interruption is also recoverable.
                image.id = tmp.id;
                stage = Some(tmp);
                saved = self.publish(dir, &saved)?;
            }
            #[cfg(test)]
            pause_at("repair", path);
            self.slots[i].install(path, i, forward, stage.as_ref())?;
            #[cfg(test)]
            pause_at("repaired", path);
        }
        // A previous process may have stopped between rename and fsync,
        // even where the desired image was already visible on entry.
        for (slot, path) in self.slots.iter().zip(&paths) {
            if slot.old != slot.new {
                sync_parent(path)?;
            }
        }
        self.verify(&paths, forward)?;
        if let Some(original) = unchanged {
            require(attributes(&target.path, &stamp(&self.slots[0].old))? == original)?;
        }
        guard.check_lock()?;
        check_publisher(target, held)?;
        require(nearest_parent(&target.path)? == parent)?;
        Self::clean(dir, &saved)
    }
}

fn next_states(
    original: &Option<Image>,
    expected: &Snapshot,
    next: Option<&SubscriptionSpec>,
    state: Option<SubscriptionState>,
) -> Result<Option<Vec<u8>>> {
    let key = &expected.target.state_key;
    let mut rows = table(original)?;
    if let Some(spec) = next {
        let mut state = state.ok_or_else(unavailable)?;
        state.schema = VERSION;
        let record = state.record.as_mut().ok_or_else(unavailable)?;
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::SealRow, record.base.len());
        record.reseal(key, spec)?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::EncodeRow, 0);
        let bytes = encode(&state)?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        require(bytes.len() <= MAX_ITEM)?;
        #[cfg(all(test, target_os = "linux"))]
        migration_probe::mark(Mp::EncodeRow, bytes.len());
        rows.insert(key.clone(), serde_json::from_slice(&bytes).map_err(|_| unavailable())?);
    } else if expected.spec.is_some() {
        require(state.is_none())?;
        rows.remove(key);
    } else {
        require(state == expected.state)?;
        return Ok(original.as_ref().map(|i| i.bytes.clone()));
    }
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::EncodeTable, 0);
    let mut bytes = encode(&rows)?;
    bytes.push(b'\n');
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    #[cfg(all(test, target_os = "linux"))]
    migration_probe::mark(Mp::EncodeTable, rows.len());
    #[cfg(all(test, target_os = "linux"))]
    migration_probe::mark(Mp::Proposed, bytes.len());
    #[cfg(all(test, target_os = "linux"))]
    if rows.len() <= 4096 && bytes.len() > MAX_STATES {
        migration_probe::mark(Mp::TableLimit, MAX_STATES);
    }
    require(bytes.len() <= MAX_STATES && rows.len() <= 4096)?;
    #[cfg(all(test, target_os = "linux"))]
    migration_probe::scaled_limit(bytes.len());
    #[cfg(test)]
    require(bytes.len() <= STATE_BUDGET.with(|budget| budget.get()))?;
    #[cfg(all(test, target_os = "linux"))]
    migration_probe::mark(Mp::Admitted, bytes.len());
    Ok(Some(bytes))
}

fn next_manifest(original: &Option<Image>, plan: &ProfileManifest) -> Result<Option<Vec<u8>>> {
    if &manifest(original)? == plan {
        return Ok(original.as_ref().map(|i| i.bytes.clone()));
    }
    if plan == &ProfileManifest::default() {
        return Ok(None);
    }
    let mut bytes = serde_json::to_vec_pretty(plan).map_err(|_| unavailable())?;
    bytes.push(b'\n');
    require(bytes.len() <= MAX_MANIFEST)?;
    Ok(Some(bytes))
}

pub(crate) fn write_manifest(guard: &StoreGuard, next: &ProfileManifest) -> Result<()> {
    guard.verify()?;
    require(guard.exclusive)?;
    let path = guard.dir.join(PROFILES_FILE);
    let original = read(&path, MAX_MANIFEST, false)?;
    let previous = manifest(&original)?;
    require(previous.subscriptions == next.subscriptions)?;
    if previous.active != next.active {
        guard.relock(None)?;
    }
    let bytes = next_manifest(&original, next)?;
    if original.as_ref().map(|image| &image.bytes) == bytes.as_ref() {
        return Ok(());
    }
    if next.subscriptions.is_empty() {
        guard.verify()?;
        require(stamp(&read(&path, MAX_MANIFEST, false)?) == stamp(&original))?;
        if let Some(bytes) = bytes {
            config_files::write_cow_json(&path, &bytes).map_err(|_| unavailable())?;
        } else {
            fs::remove_file(&path).map_err(|_| unavailable())?;
            sync_parent(&path).map_err(|_| unknown())?;
        }
    } else {
        check_parent(&guard.dir)?;
        let (slot, stage) = Slot::stage(&path, original, bytes)?;
        slot.preflight(&path)?;
        guard.verify()?;
        slot.install(&path, 2, true, stage.as_ref()).map_err(|_| unknown())?;
    }
    let published = read(&path, MAX_MANIFEST, false).map_err(|_| unknown())?;
    if &manifest(&published).map_err(|_| unknown())? != next {
        return Err(unknown());
    }
    guard.reads.borrow_mut().profiles = Some(stamp(&published));
    guard.verify().map_err(|_| unknown())?;
    guard.reads.take();
    Ok(())
}

pub(crate) fn sensitive_warnings(dir: &Path) -> bool {
    // The loader's warnings may quote untrusted values. On parse failure
    // we cannot safely distinguish a local profile from a subscription.
    !read(&dir.join(PROFILES_FILE), MAX_MANIFEST, false)
        .and_then(|image| manifest(&image))
        .is_ok_and(|m| m.subscriptions.is_empty())
}

pub(crate) fn commit(guard: &StoreGuard, expected: &Snapshot, plan: CommitPlan) -> Result<()> {
    #[cfg(all(test, target_os = "linux"))]
    let _timing = migration_probe::span(Mp::Commit, 0);
    let dir = &guard.dir;
    let home = expected.home.as_deref();
    require(guard.exclusive)?;
    check_parent(dir)?;
    guard.verify()?;
    let target = resolve_profile(dir, home, &expected.file)?;
    require(target == expected.target && metadata(&dir.join(TXN))?.is_none())?;
    check_target(dir, &target)?;
    let next = bound(dir, home, &plan.manifest, &target)?;
    require(expected.spec.is_some() || next.is_some())?;
    require(expected.effective.as_ref().is_none_or(|e| e.len() <= MAX_LOCAL))?;
    require(plan.effective.as_ref().is_none_or(|e| e.len() <= MAX_LOCAL))?;
    let paths = paths(dir, &target);
    let states = read(&paths[1], MAX_STATES, true)?;
    let profiles = read(&paths[2], MAX_MANIFEST, false)?;
    if (expected.spec.is_some() && expected.state_stamp.as_ref() != Some(&stamp(&states)))
        || expected.manifest_stamp != stamp(&profiles)
    {
        return Err(stale());
    }
    let old = manifest(&profiles)?;
    require(old == expected.manifest && bound(dir, home, &old, &target)? == expected.spec)?;
    // Local snapshots deliberately have no state stamp. Only an initial bind
    // may establish it here: read, validate, and retain the entire old image
    // under the root lock. verify(false) rechecks all bytes under both locks.
    if expected.spec.is_none() {
        require(!table(&states)?.contains_key(&target.state_key))?;
    }
    let next_states = next_states(&states, expected, next.as_ref(), plan.state)?;
    let next_profiles = next_manifest(&profiles, &plan.manifest)?;
    // Do not make directories until root-side admission has passed. Retain
    // Q and fallback observations across every parent reorder/upgrade.
    let changing = plan.effective != expected.effective;
    let parent = target.path.parent().ok_or_else(unavailable)?;
    if changing {
        directory(parent, true)?;
        guard.created_parent(&target.path)?;
    }
    guard.observe_parent(&target.path)?;
    guard.relock(changing.then_some(&target.path))?;
    let publisher = if metadata(parent)?.is_some() {
        let id = directory_id(parent)?;
        guard.parents.borrow().get(&id).ok_or_else(stale)?.file.clone()
    } else {
        None
    };
    if changing {
        require(publisher.is_some())?;
        check_writable(&target.path)?;
    }
    let effective = read(&paths[0], MAX_LOCAL, false)?;
    if effective.as_ref().map(|e| e.id) != expected.identity
        || effective.as_ref().map(|e| &e.bytes) != expected.effective.as_ref()
    {
        return Err(stale());
    }
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::StageSlots, 0);
    let (e, stage_e) = Slot::stage(&paths[0], effective, plan.effective)?;
    let (s, stage_s) = Slot::stage(&paths[1], states, next_states)?;
    let (m, stage_m) = Slot::stage(&paths[2], profiles, next_profiles)?;
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    let stages = [stage_e, stage_s, stage_m];
    let mut log = Journal {
        version: VERSION,
        committed: false,
        file: expected.file.clone(),
        location: location(dir, &target)?,
        slots: [e, s, m],
    };
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::Validate, 0);
    log.validate(dir, home, &target)?;
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    if log.slots.iter().all(|s| s.old == s.new) {
        guard.reset();
        return Ok(());
    }
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::VerifyOld, 0);
    log.verify(&paths, false)?;
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    guard.verify()?;
    check_publisher(&target, publisher.as_deref())?;
    let dependencies = || guard.reads.borrow().verify_files(changing.then_some(&target.path));
    let mut published = None;
    let result = (|| -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::Prepared, 0);
        let prepared = log.publish(dir, &None)?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        published = Some(prepared.clone());
        #[cfg(test)]
        pause_at("prepared", dir);
        for i in log.order(true) {
            guard.check_lock()?;
            check_publisher(&target, publisher.as_deref())?;
            if i == 2 {
                dependencies()?;
            }
            #[cfg(all(test, target_os = "linux"))]
            let timing = migration_probe::span(Mp::Install, 0);
            log.slots[i].install(&paths[i], i, true, stages[i].as_ref())?;
            #[cfg(all(test, target_os = "linux"))]
            drop(timing);
        }
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::VerifyNew, 0);
        log.verify(&paths, true)?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        guard.check_lock()?;
        check_publisher(&target, publisher.as_deref())?;
        dependencies()?;
        log.committed = true;
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::Committed, 0);
        let committed = log.publish(dir, &prepared)?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        #[cfg(test)]
        pause_at("committed", dir);
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::VerifyNew, 0);
        log.verify(&paths, true)?;
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        guard.check_lock()?;
        check_publisher(&target, publisher.as_deref())?;
        dependencies()?;
        #[cfg(all(test, target_os = "linux"))]
        let _timing = migration_probe::span(Mp::Clean, 0);
        Journal::clean(dir, &committed)
    })();
    if result.is_err() {
        #[cfg(all(test, target_os = "linux"))]
        let _timing = migration_probe::span(Mp::Repair, 0);
        // A failure after rename but before directory sync is ambiguous.
        // Only report ordinary failure after a proven rollback.
        guard.check_lock().map_err(|_| unknown())?;
        check_publisher(&target, publisher.as_deref()).map_err(|_| unknown())?;
        match Journal::load(dir) {
            Ok(Some((txn, saved))) if !txn.committed && published.as_ref() == Some(&saved) => {
                // Do not release/reacquire the common lock during rollback.
                txn.validate(dir, home, &target).map_err(|_| unknown())?;
                txn.repair(guard, &target, publisher.as_deref(), saved).map_err(|_| unknown())?;
            }
            Ok(None) if published.is_none() && log.verify(&paths, false).is_ok() => {}
            _ => return Err(unknown()),
        }
    }
    guard.reset();
    #[cfg(all(test, target_os = "linux"))]
    if result.is_ok() {
        migration_probe::mark(Mp::CommittedRow, 0);
    }
    result
}

pub(crate) fn recover(guard: &StoreGuard, home: Option<&Path>) -> Result<()> {
    guard.check_lock().map_err(|err| lock_error(&guard.dir, guard.pending.get(), err))?;
    if !guard.exclusive {
        return guard.finish_read();
    }
    let dir = &guard.dir;
    guard.reset();
    if let Some((txn, saved)) = Journal::load(dir).map_err(|_| unknown())? {
        #[cfg(all(test, target_os = "linux"))]
        let _timing = migration_probe::span(Mp::Replay, 0);
        check_parent(dir).map_err(|_| unknown())?;
        txn.replay(guard, home, saved).map_err(|_| unknown())?;
    }
    guard.pending.set(false);
    guard.finish_read()?;
    // Migration is best effort for untrusted inputs, never for an uncertain
    // commit. A damaged table must not prevent reading an unrelated local E.
    #[cfg(all(test, target_os = "linux"))]
    let timing = migration_probe::span(Mp::Scan, 0);
    let Ok(Some(profiles)) = read(&dir.join(PROFILES_FILE), MAX_MANIFEST, false) else {
        return Ok(());
    };
    let Ok(m) = manifest(&Some(profiles)) else { return Ok(()) };
    if m.subscriptions.is_empty() {
        return Ok(());
    }
    let Ok(image) = read(&dir.join(SUBSCRIPTIONS_STATE_FILE), MAX_STATES, true) else {
        return Ok(());
    };
    let Ok(rows) = table(&image) else { return Ok(()) };
    #[cfg(all(test, target_os = "linux"))]
    drop(timing);
    for spec in m.subscriptions {
        let Ok(target) = resolve_profile(dir, home, &spec.file) else { continue };
        let Some(row) = rows.get(&target.state_key) else { continue };
        if !legacy(row) {
            continue;
        }
        #[cfg(all(test, target_os = "linux"))]
        let _row = migration_probe::row(&spec.file);
        guard.check_read()?;
        guard.reset();
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::Snapshot, 0);
        let Ok(snap) = snapshot(guard, home, &spec.file) else {
            guard.finish_read()?;
            continue;
        };
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::Migrate, 0);
        let Ok(record) = migrate(&snap) else { continue };
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        let Some(mut state) = snap.state.clone() else { continue };
        state.schema = VERSION;
        state.record = Some(record);
        state.etag = None;
        state.last_modified = None;
        state.last_error = None;
        let plan = CommitPlan {
            manifest: snap.manifest.clone(),
            effective: snap.effective.clone(),
            state: Some(state),
        };
        if let Err(err) = commit(guard, &snap, plan) {
            #[cfg(all(test, target_os = "linux"))]
            migration_probe::mark(Mp::RejectedRow, 0);
            if err.code == Some(ERR_CONFIG_COMMIT_UNKNOWN) {
                #[cfg(all(test, target_os = "linux"))]
                migration_probe::mark(Mp::Unknown, 0);
                return Err(err);
            }
            // Preflight rejection or a proven rollback is local to this
            // row. A lost lock or any remaining decision is not.
            guard.finish_read()?;
        }
    }
    guard.check_read()?;
    guard.reset();
    guard.finish_read()
}

#[cfg(all(test, target_os = "linux"))]
use migration_probe::Point as Mp;

#[cfg(all(test, target_os = "linux"))]
mod migration_probe {
    use std::cell::RefCell;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    // Wire IDs, in order within each group. Only lengths and numeric labels cross this boundary.
    #[derive(Clone, Copy)]
    #[repr(u8)]
    pub(super) enum Point {
        Start = 1, Fixture, LockRead, Recover, Inspect, ReadBack, Release, Unlink, Done,
        RootShared = 10, RootExclusive, ParentShared, ParentExclusive, Wait, Acquired, Relock,
        Scan = 17, Row, Snapshot, Migrate, Commit, CommittedRow, RejectedRow, Unknown,
        TableParse = 25, SealRow, EncodeRow, EncodeTable, Proposed, TableLimit, ScaledLimit, Admitted,
        StageSlots = 33, Validate, VerifyOld, Prepared, Install, VerifyNew, Committed, Clean,
        Repair = 41, LogEncode, LogBytes, DigestBody, Replay, DecisionCheck, StageCheck,
        Digest = 48, Read, Write, FileSync, DirSync, ParseBase, Apply,
    }

    enum Edge { Begin = 1, End, Mark }

    struct Trace {
        out: File,
        start: Instant,
        cpu0: u64,
        seq: u32,
        pass: u8,
        row: u8,
        scale: usize,
    }

    thread_local! {
        static ACTIVE: RefCell<Option<Trace>> = const { RefCell::new(None) };
    }

    fn fail() -> ! {
        panic!("migration timing failed")
    }

    fn cpu_ns() -> u64 {
        let mut ts = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: ts is writable and only read on successful initialization by clock_gettime.
        let ts = unsafe {
            if libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, ts.as_mut_ptr()) != 0 {
                fail();
            }
            ts.assume_init()
        };
        if !(0..1_000_000_000).contains(&ts.tv_nsec) {
            fail();
        }
        u64::try_from(ts.tv_sec).ok()
            .and_then(|s| s.checked_mul(1_000_000_000))
            .and_then(|s| s.checked_add(ts.tv_nsec as u64))
            .unwrap_or_else(|| fail())
    }

    fn active() -> bool {
        ACTIVE.with(|cell| cell.borrow().is_some())
    }

    fn emit(edge: Edge, point: Point, bytes: u64) {
        ACTIVE.with(|cell| {
            let mut state = cell.borrow_mut();
            let Some(t) = state.as_mut() else { return };
            let wall = u64::try_from(t.start.elapsed().as_nanos()).unwrap_or_else(|_| fail());
            let cpu = cpu_ns().checked_sub(t.cpu0).unwrap_or_else(|| fail());
            t.seq += 1;
            let frame = format!("{} {} {} {} {} {} {bytes} {wall} {cpu}\n",
                t.seq, t.scale, t.pass, t.row, edge as u8, point as u8);
            if t.seq > 26_000 || frame.len() > 160 || t.out.write_all(frame.as_bytes()).is_err() {
                fail();
            }
        });
    }

    pub(super) fn start(scale: usize) {
        if std::env::var_os("REF_TEST_MIGRATION_TIMING").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return;
        }
        let dir = PathBuf::from(std::env::var_os("TMPDIR").unwrap_or_else(|| fail()));
        let meta = dir.symlink_metadata().unwrap_or_else(|_| fail());
        if active() || !matches!(scale, 1 | 64) || !dir.is_absolute() || !meta.is_dir()
            || meta.mode() & 0o7777 != 0o700 || dir.canonicalize().ok().as_ref() != Some(&dir)
        {
            fail();
        }
        let out = OpenOptions::new().write(true).create_new(true).mode(0o600)
            .custom_flags(libc::O_NOFOLLOW).open(dir.join("migration.frames")).unwrap_or_else(|_| fail());
        ACTIVE.with(|cell| {
            *cell.borrow_mut() = Some(Trace {
                out, start: Instant::now(), cpu0: cpu_ns(), seq: 0, pass: 0, row: 0, scale,
            });
        });
        mark(Point::Start, 0);
    }

    pub(super) fn finish() {
        mark(Point::Done, 0);
        ACTIVE.with(|cell| drop(cell.take()));
    }

    pub(super) fn context(pass: u8, row: u8) {
        ACTIVE.with(|cell| {
            if let Some(t) = cell.borrow_mut().as_mut() {
                t.pass = pass;
                t.row = row;
            }
        });
    }

    pub(super) fn mark(point: Point, bytes: usize) {
        emit(Edge::Mark, point, bytes as u64);
    }

    pub(super) struct Span(Option<Point>);

    pub(super) fn span(point: Point, bytes: usize) -> Span {
        if !active() { return Span(None); }
        emit(Edge::Begin, point, bytes as u64);
        Span(Some(point))
    }

    impl Drop for Span {
        fn drop(&mut self) {
            if let Some(point) = self.0 && !std::thread::panicking() {
                emit(Edge::End, point, 0);
                if matches!(point, Point::Row) {
                    ACTIVE.with(|cell| {
                        if let Some(t) = cell.borrow_mut().as_mut() { t.row = 0; }
                    });
                }
            }
        }
    }

    pub(super) fn row(file: &str) -> Span {
        if !active() { return Span(None); }
        let index = (0u8..16).find(|i| file == format!("p{i}.json")).unwrap_or_else(|| fail());
        ACTIVE.with(|cell| {
            if let Some(t) = cell.borrow_mut().as_mut() { t.row = index + 1; }
        });
        span(Point::Row, 0)
    }

    pub(super) fn lock_span(path: &Path, exclusive: bool) -> Span {
        if !active() { return Span(None); }
        let parent = path.file_name() == Some(std::ffi::OsStr::new(super::PARENT_LOCK));
        span(match (parent, exclusive) {
            (false, false) => Point::RootShared,
            (false, true) => Point::RootExclusive,
            (true, false) => Point::ParentShared,
            (true, true) => Point::ParentExclusive,
        }, 0)
    }

    pub(super) fn scaled_limit(len: usize) {
        if !active() { return; }
        let limit = super::STATE_BUDGET.with(|budget| budget.get());
        if len > limit { mark(Point::ScaledLimit, limit); }
    }
}

#[cfg(test)]
thread_local! {
    static PARENT_TRACE: std::cell::RefCell<Option<Vec<(FileId, bool)>>> = const { std::cell::RefCell::new(None) };
    static FAIL_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static STATE_BUDGET: std::cell::Cell<usize> = const { std::cell::Cell::new(MAX_STATES) };
    static FAIL_SYNC: std::cell::RefCell<Option<(PathBuf, usize)>> = const { std::cell::RefCell::new(None) };
    static SWAP_AFTER_VERIFY: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn pause_at(point: &str, path: &Path) {
    if std::env::var("REF_TEST_STORE_POINT").as_deref() != Ok(point)
        || std::env::var_os("REF_TEST_STORE_PATH").as_deref() != Some(path.as_os_str())
    {
        return;
    }
    let Some(root) = std::env::var_os("REF_TEST_STORE_GATE") else { return };
    let root = PathBuf::from(root);
    let ready = root.join("paused");
    if ready.exists() {
        return;
    }
    fs::write(ready, b"ready").unwrap();
    let until = Instant::now() + Duration::from_secs(60);
    while !root.join("release").is_file() {
        assert!(Instant::now() < until, "unreleased store fixture");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
fn before_sync(path: &Path) -> Result<()> {
    pause_at("installed", path);
    FAIL_SYNC.with(|fail| {
        if let Some((target, count)) = fail.borrow_mut().as_mut()
            && target.as_path() == path && *count > 0
        {
            *count -= 1;
            return Err(unavailable());
        }
        Ok(())
    })
}

#[inline]
fn boundary() {
    #[cfg(test)]
    FAIL_AFTER.with(|counter| {
        if let Some(remaining) = counter.get() {
            counter.set(remaining.checked_sub(1));
            assert_ne!(remaining, 0, "simulated interruption");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    const TEAM: &str = "profiles/team.json";
    const OLD: &[u8] = b"{\"a\":1}\n";
    const NEW: &[u8] = b"{\"a\":2}\n";

    struct Root(PathBuf);

    impl Root {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("ref-store-{}", token()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn spec() -> SubscriptionSpec {
        SubscriptionSpec {
            name: None,
            file: TEAM.to_owned(),
            url: "https://example.invalid".to_owned(),
            auto_update: false,
            interval_minutes: 60,
            update_on_startup: None,
        }
    }

    fn bind(guard: &StoreGuard, bytes: &[u8]) -> Result<()> {
        bind_file(guard, TEAM, bytes)
    }

    fn bind_file(guard: &StoreGuard, name: &str, bytes: &[u8]) -> Result<()> {
        let snap = snapshot(guard, None, name)?;
        let mut manifest = snap.manifest.clone();
        let mut spec = spec();
        spec.file = snap.file.clone();
        spec.auto_update = bytes == NEW;
        let mut state = snap.state.clone().unwrap_or_default();
        state.schema = VERSION;
        state.record = Some(Record::new(&spec.url, String::from_utf8(bytes.to_owned()).unwrap()));
        state.content_sha256 = Some(sha256(bytes));
        manifest.subscriptions = vec![spec];
        commit(guard, &snap, CommitPlan { manifest, state: Some(state), effective: Some(bytes.to_owned()) })
    }

    fn interrupt(after: usize, f: impl FnOnce() -> Result<()>) -> bool {
        FAIL_AFTER.with(|v| v.set(Some(after)));
        let result = catch_unwind(AssertUnwindSafe(f));
        FAIL_AFTER.with(|v| v.set(None));
        match result {
            Ok(value) => {
                value.unwrap();
                false
            }
            Err(_) => true,
        }
    }

    #[test]
    fn recover_each_boundary() {
        let mut old_seen = false;
        let mut new_seen = false;
        for step in 0..128 {
            let root = Root::new();
            let guard = lock(&root.0, true).unwrap();
            bind(&guard, OLD).unwrap();
            let failed = interrupt(step, || bind(&guard, NEW));
            drop(guard);
            let mut generation = None;
            for _ in 0..2 {
                let guard = lock_read(&root.0).unwrap();
                recover(&guard, None).unwrap();
                let snap = snapshot(&guard, None, TEAM).unwrap();
                assert!(snap.status == Some(EditStatus::Ready));
                let new = snap.spec.as_ref().unwrap().auto_update;
                let bytes = if new { NEW } else { OLD };
                old_seen |= !new;
                new_seen |= new;
                assert!(snap.effective.as_deref() == Some(bytes));
                assert!(snap.record().unwrap().base.as_bytes() == bytes);
                assert_eq!(*generation.get_or_insert(new), new);
                assert!(!root.0.join(TXN).exists());
            }
            if !failed {
                assert!(old_seen && new_seen);
                return;
            }
        }
        panic!("not all boundaries exercised");
    }

    #[test]
    fn interrupted_rollback_is_idempotent_and_drift_stops_repair() {
        // Locate rather than assume the boundary after publishing E but
        // before publishing a decision. Interrupt each repair in turn.
        for stop in 0..128 {
            let root = Root::new();
            let guard = lock(&root.0, true).unwrap();
            bind(&guard, OLD).unwrap();
            assert!(interrupt(stop, || bind(&guard, NEW)));
            if !root.0.join(TXN).exists() || fs::read(root.0.join(TEAM)).unwrap() != NEW {
                continue;
            }
            assert!(snapshot(&guard, None, TEAM).is_err());
            for step in 0..128 {
                if !interrupt(step, || recover(&guard, None)) {
                    break;
                }
            }
            recover(&guard, None).unwrap();
            assert!(fs::read(root.0.join(TEAM)).unwrap() == OLD);
            assert!(interrupt(stop, || bind(&guard, NEW)));
            let path = root.0.join(TEAM);
            fs::write(&path, b"{}").unwrap();
            assert_eq!(recover(&guard, None).unwrap_err().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
            assert!(fs::read(path).unwrap() == b"{}");
            assert!(root.0.join(TXN).exists());
            return;
        }
        panic!("missing prepared boundary");
    }

    #[test]
    fn local_read_needs_neither_private_storage_nor_subscription_budget() {
        let root = Root::new();
        let local = "local.json";
        let manifest = ProfileManifest { active: Some(local.into()), ..Default::default() };
        fs::write(root.0.join(PROFILES_FILE), encode(&manifest).unwrap()).unwrap();
        fs::write(root.0.join(SUBSCRIPTIONS_STATE_FILE), b"{").unwrap();
        let mut raw = b"{}".to_vec();
        raw.resize(MAX_LOCAL + 1, b' ');
        fs::write(root.0.join(local), &raw).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root.0, fs::Permissions::from_mode(0o555)).unwrap();
        }
        {
            let guard = lock_read(&root.0).unwrap();
            recover(&guard, None).unwrap();
            let snap = snapshot(&guard, None, local).unwrap();
            assert!(snap.effective.as_deref() == Some(raw.as_slice()));
            assert!(snap.state_stamp.is_none());
            assert!(!root.0.join(LOCK).exists());
            assert!(!root.0.join(PARENT_LOCK).exists());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root.0, fs::Permissions::from_mode(0o775)).unwrap();
        }
        let guard = lock(&root.0, true).unwrap();
        let mut next = manifest;
        next.files.push("nested/other.json".into());
        write_manifest(&guard, &next).unwrap();
        assert_eq!(fs::read(root.0.join(SUBSCRIPTIONS_STATE_FILE)).unwrap(), b"{");
        assert!(bind(&guard, NEW).is_err());
        assert!(!root.0.join("profiles").exists());
        assert!(!root.0.join(TXN).exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn distinct_case_sensitive_files_are_not_aliases() {
        let root = Root::new();
        let guard = lock(&root.0, true).unwrap();
        bind(&guard, OLD).unwrap();
        let other = "profiles/TEAM.json";
        if !root.0.join(other).exists() {
            fs::write(root.0.join(other), NEW).unwrap();
            assert!(snapshot(&guard, None, other).unwrap().spec.is_none());
            assert!(snapshot(&guard, None, TEAM).unwrap().spec.is_some());
        }
    }

    #[test]
    fn missing_name_uses_directory_rules() {
        let root = Root::new();
        let dir = &root.0;
        let guard = lock(dir, true).unwrap();
        let name = "CASE.json";
        bind_file(&guard, name, OLD).unwrap();
        let lower = dir.join("case.json");
        let folded = lower.exists();
        if folded {
            assert!(snapshot(&guard, None, "case.json").is_err());
        } else {
            fs::write(&lower, NEW).unwrap();
            assert!(snapshot(&guard, None, "case.json").unwrap().spec.is_none());
            fs::remove_file(&lower).unwrap();
        }
        drop(guard);
        fs::remove_file(dir.join(name)).unwrap();
        let guard = lock_read(dir).unwrap();
        let other = snapshot(&guard, None, "case.json");
        if folded {
            assert!(other.is_err());
        } else if case_sensitive(dir).is_ok_and(|s| s) {
            assert!(other.unwrap().spec.is_none());
        } else {
            assert!(other.is_err());
        }
        let composed = dir.join("café.json");
        let split = dir.join("cafe\u{301}.json");
        fs::write(&composed, OLD).unwrap();
        let normalized = split.exists();
        fs::remove_file(&composed).unwrap();
        if normalized {
            assert!(!matches!(same_path(&composed, &split), Ok(false)));
        }
        #[cfg(windows)]
        for bad in ["REF~1.JSON", "ref.json.", "ref.json ", "ref.json:stream"] {
            assert!(canonical(&dir.join(bad)).is_err() || check_path(&dir.join(bad)).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn readonly_parent_state_only() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mode = |p: &Path, value| fs::set_permissions(p, fs::Permissions::from_mode(value)).unwrap();
        for existing in [false, true] {
            let root = Root::new();
            let shared = Root::new();
            let path = shared.0.join("external.json");
            let name = path.to_str().unwrap();
            let lock_path = shared.0.join(PARENT_LOCK);
            let dir = &root.0;
            // Seed a legacy binding, including a private state table, with
            // no writes through the external publisher.
            let spec = SubscriptionSpec { file: name.into(), ..spec() };
            let manifest = ProfileManifest { subscriptions: vec![spec], ..Default::default() };
            let row = serde_json::json!({"content_sha256": sha256(OLD), "etag":"old"});
            let key = resolve_profile(dir, None, name).unwrap().state_key;
            let rows = BTreeMap::from([(key, row)]);
            create_private(&dir.join(PROFILES_FILE)).unwrap().write_all(&encode(&manifest).unwrap()).unwrap();
            create_private(&dir.join(SUBSCRIPTIONS_STATE_FILE)).unwrap().write_all(&encode(&rows).unwrap()).unwrap();
            create_private(&path).unwrap().write_all(OLD).unwrap();
            let identity = path.metadata().unwrap().ino();
            if existing {
                let held = acquire(&lock_path, true, true).unwrap();
                assert!(acquire_until(&lock_path, false, false, Instant::now()).is_err());
                drop(held);
                mode(&lock_path, 0o400);
            }
            mode(&shared.0, 0o555);
            if !existing && !readonly_parent(&shared.0).unwrap() {
                // Privileged test users are not the read-only case.
                mode(&shared.0, 0o700);
                continue;
            }
            let old = snapshot(&lock(dir, true).unwrap(), None, name).unwrap();
            assert_eq!(old.status, Some(EditStatus::BaselineMissing));
            let guard = lock_read(dir).unwrap();
            recover(&guard, None).unwrap();
            let migrated = snapshot(&guard, None, name).unwrap();
            assert_eq!(migrated.status, Some(EditStatus::Ready));
            assert_ne!(old.revision, migrated.revision);
            assert!(migrated.state.unwrap().etag.is_none());
            drop(guard);
            // A privileged process may have actual write access despite
            // the mode. Unprivileged E mutation must never fall back to read.
            if readonly_parent(&shared.0).unwrap() {
                assert!(bind_file(&lock(dir, true).unwrap(), name, NEW).is_err());
            }
            let guard = lock(dir, true).unwrap();
            let snap = snapshot(&guard, None, name).unwrap();
            let next = ProfileManifest { files: vec![name.into()], ..Default::default() };
            commit(&guard, &snap, CommitPlan {
                manifest: next, state: None, effective: snap.effective.clone(),
            }).unwrap();
            assert!(snapshot(&guard, None, name).unwrap().spec.is_none());
            assert_eq!(fs::read(&path).unwrap(), OLD);
            assert_eq!(path.metadata().unwrap().ino(), identity);
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
            assert_eq!(shared.0.metadata().unwrap().mode() & 0o777, 0o555);
            assert_eq!(lock_path.exists(), existing);
            mode(&shared.0, 0o700);
            if existing {
                assert_eq!(lock_path.metadata().unwrap().mode() & 0o777, 0o400);
                fs::rename(&lock_path, shared.0.join("old-lock")).unwrap();
                create_private(&lock_path).unwrap();
                assert!(guard.finish_read().is_err());
            }
        }
        let root = Root::new();
        let missing = root.0.join("other/missing.json");
        let name = missing.to_str().unwrap();
        let guard = lock(&root.0, true).unwrap();
        let manifest = ProfileManifest {
            subscriptions: vec![SubscriptionSpec { file: name.into(), ..spec() }],
            ..Default::default()
        };
        create_private(&root.0.join(PROFILES_FILE)).unwrap().write_all(&encode(&manifest).unwrap()).unwrap();
        let snap = snapshot(&guard, None, name).unwrap();
        commit(&guard, &snap, CommitPlan {
            manifest: ProfileManifest::default(), state: None, effective: None,
        }).unwrap();
        assert!(!root.0.join("other").exists());
    }

    #[test]
    fn replay_does_not_infer_old_group() {
        let root = Root::new();
        let dir = &root.0;
        let guard = lock(dir, true).unwrap();
        bind(&guard, OLD).unwrap();
        let snap = snapshot(&guard, None, TEAM).unwrap();
        let target = snap.target;
        let [e, s, m] = paths(dir, &target);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(e.parent().unwrap(), fs::Permissions::from_mode(0o2700)).unwrap();
        }
        let state = read(&s, MAX_STATES, true).unwrap();
        let profiles = read(&m, MAX_MANIFEST, false).unwrap();
        let log = Journal {
            version: VERSION, committed: false, file: TEAM.into(),
            location: location(dir, &target).unwrap(),
            slots: [
                Slot { old: read(&e, MAX_LOCAL, false).unwrap(), new: None },
                Slot { old: state, new: None },
                Slot { old: profiles, new: None },
            ],
        };
        log.publish(dir, &None).unwrap();
        fs::remove_file(&e).unwrap();
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
            let parent = e.parent().unwrap();
            let old_gid = parent.metadata().unwrap().gid();
            // SAFETY: the first call requests a count. The second receives
            // precisely that many writable gid slots in a temporary vector.
            let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
            assert!(count >= 0);
            let mut groups = vec![0; count as usize];
            assert_eq!(unsafe { libc::getgroups(count, groups.as_mut_ptr()) }, count);
            if let Some(other) = groups.into_iter().find(|gid| *gid != old_gid) {
                chown(parent, None, Some(other)).unwrap();
                fs::set_permissions(parent, fs::Permissions::from_mode(0o2700)).unwrap();
                assert_eq!(parent.metadata().unwrap().gid(), other);
            }
        }
        // Even an unchanged parent is not proof of the old group or ACL.
        let saved = fs::read(dir.join(TXN)).unwrap();
        for _ in 0..2 {
            assert_eq!(recover(&guard, None).unwrap_err().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
            assert_eq!(fs::read(dir.join(TXN)).unwrap(), saved);
            assert!(!e.exists());
        }
    }

    #[test]
    fn migration_is_per_row() {
        // Scale the 16 x 2 MiB / 32 MiB case by 64. The 16th legacy
        // entry fits, but upgrading its row would overflow the table.
        #[cfg(all(test, target_os = "linux"))]
        migration_probe::start(64);
        migration_budget(64);
        #[cfg(all(test, target_os = "linux"))]
        migration_probe::finish();
    }

    #[test]
    fn migration_at_table_limit() {
        #[cfg(all(test, target_os = "linux"))]
        migration_probe::start(1);
        migration_budget(1);
        #[cfg(all(test, target_os = "linux"))]
        migration_probe::finish();
    }

    fn migration_budget(scale: usize) {
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::Fixture, 0);
        STATE_BUDGET.with(|limit| limit.set(MAX_STATES / scale));
        let root = Root::new();
        let mut manifest = ProfileManifest::default();
        let mut rows = BTreeMap::new();
        let mut bytes = b"{}".to_vec();
        bytes.resize(2 * MIB / scale, b' ');
        let row = serde_json::json!({"content_sha256": sha256(&bytes), "etag": "legacy"});
        for index in 0..16 {
            let file = format!("p{index}.json");
            fs::write(root.0.join(&file), &bytes).unwrap();
            manifest.subscriptions.push(SubscriptionSpec { file: file.clone(), ..spec() });
            rows.insert(file, row.clone());
        }
        create_private(&root.0.join(PROFILES_FILE)).unwrap().write_all(&encode(&manifest).unwrap()).unwrap();
        let state = root.0.join(SUBSCRIPTIONS_STATE_FILE);
        create_private(&state).unwrap().write_all(&encode(&rows).unwrap()).unwrap();
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        let mut previous = None;
        for _ in 0..2 {
            #[cfg(all(test, target_os = "linux"))]
            {
                if previous.is_some() {
                    migration_probe::mark(Mp::Release, 0);
                }
                migration_probe::context(if previous.is_none() { 1 } else { 2 }, 0);
            }
            #[cfg(all(test, target_os = "linux"))]
            let timing = migration_probe::span(Mp::LockRead, 0);
            let guard = lock_read(&root.0).unwrap();
            #[cfg(all(test, target_os = "linux"))]
            drop(timing);
            #[cfg(all(test, target_os = "linux"))]
            let timing = migration_probe::span(Mp::Recover, 0);
            recover(&guard, None).unwrap();
            #[cfg(all(test, target_os = "linux"))]
            drop(timing);
            #[cfg(all(test, target_os = "linux"))]
            let _inspect = migration_probe::span(Mp::Inspect, 0);
            #[cfg(all(test, target_os = "linux"))]
            let timing = migration_probe::span(Mp::ReadBack, 0);
            let table = read_states(&root.0).unwrap();
            #[cfg(all(test, target_os = "linux"))]
            drop(timing);
            assert_eq!(table.len(), 16);
            assert!(table["p14.json"].record.is_some());
            assert!(table["p14.json"].etag.is_none());
            assert_eq!(table["p15.json"].etag.as_deref(), Some("legacy"));
            #[cfg(all(test, target_os = "linux"))]
            let timing = migration_probe::span(Mp::Snapshot, 0);
            let snap = snapshot(&guard, None, "p15.json").unwrap();
            #[cfg(all(test, target_os = "linux"))]
            drop(timing);
            assert_eq!(snap.status, Some(EditStatus::BaselineMissing));
            assert!(!snap.revision.is_empty());
            #[cfg(all(test, target_os = "linux"))]
            let timing = migration_probe::span(Mp::Migrate, 0);
            assert!(migrate(&snap).is_ok());
            #[cfg(all(test, target_os = "linux"))]
            drop(timing);
            #[cfg(all(test, target_os = "linux"))]
            let timing = migration_probe::span(Mp::Snapshot, 0);
            assert!(snapshot(&guard, None, "local.json").unwrap().state_stamp.is_none());
            #[cfg(all(test, target_os = "linux"))]
            drop(timing);
            #[cfg(all(test, target_os = "linux"))]
            let timing = migration_probe::span(Mp::ReadBack, 0);
            let image = fs::read(&state).unwrap();
            #[cfg(all(test, target_os = "linux"))]
            drop(timing);
            assert_eq!(&*previous.get_or_insert_with(|| image.clone()), &image);
            assert!(!root.0.join(TXN).exists());
        }
        #[cfg(all(test, target_os = "linux"))]
        migration_probe::mark(Mp::Release, 0);
        #[cfg(all(test, target_os = "linux"))]
        migration_probe::context(3, 0);
        #[cfg(all(test, target_os = "linux"))]
        let _unlink = migration_probe::span(Mp::Unlink, 0);
        let guard = lock(&root.0, true).unwrap();
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::Snapshot, 0);
        let snap = snapshot(&guard, None, "p15.json").unwrap();
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        manifest.subscriptions.pop();
        commit(&guard, &snap, CommitPlan {
            manifest, state: None, effective: snap.effective.clone(),
        }).unwrap();
        #[cfg(all(test, target_os = "linux"))]
        let timing = migration_probe::span(Mp::ReadBack, 0);
        assert_eq!(read_states(&root.0).unwrap().len(), 15);
        assert_eq!(fs::read(root.0.join("p15.json")).unwrap(), bytes);
        #[cfg(all(test, target_os = "linux"))]
        drop(timing);
        STATE_BUDGET.with(|limit| limit.set(MAX_STATES));
    }

    #[test]
    fn private_permissions_roundtrip() {
        let root = Root::new();
        let guard = lock(&root.0, true).unwrap();
        bind(&guard, OLD).unwrap();
        let path = root.0.join(TEAM);
        let id = check_writable(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for mode in [0o420, 0o640, 0o400] {
                snapshot(&guard, None, TEAM).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
                assert_eq!(guard.finish_read().unwrap_err().code, Some(ERR_CONFIG_STALE));
                guard.reset();
                assert!(bind(&guard, NEW).is_err());
                guard.reset();
                assert!(!root.0.join(TXN).exists());
                assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, mode);
                assert_eq!(fs::read(&path).unwrap(), OLD);
            }
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            #[cfg(target_os = "linux")]
            {
                use std::os::fd::AsRawFd;
                // An extra named entry with a zero mask preserves 0600;
                // mode alone must not authorize replacing the ACL.
                let mut acl = 2u32.to_le_bytes().to_vec();
                for (tag, perm, uid) in [
                    (1u16, 6u16, u32::MAX), (2, 0, 1), (4, 0, u32::MAX),
                    (16, 0, u32::MAX), (32, 0, u32::MAX),
                ] {
                    acl.extend(tag.to_le_bytes());
                    acl.extend(perm.to_le_bytes());
                    acl.extend(uid.to_le_bytes());
                }
                let file = open(&path, true).unwrap().unwrap();
                let key = c"system.posix_acl_access";
                // SAFETY: the fixture handle, ACL and name remain live.
                let result = unsafe {
                    libc::fsetxattr(file.as_raw_fd(), key.as_ptr(), acl.as_ptr().cast(), acl.len(), 0)
                };
                if result == 0 {
                    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
                    assert!(bind(&guard, NEW).is_err());
                    assert_eq!(fs::read(&path).unwrap(), OLD);
                    assert!(check_acl(&file).is_err());
                    guard.reset();
                    // SAFETY: remove the exact attribute on the same fixture.
                    assert_eq!(unsafe { libc::fremovexattr(file.as_raw_fd(), key.as_ptr()) }, 0);
                } else {
                    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ENOTSUP));
                }
            }
        }
        #[cfg(windows)]
        {
            let original = fs::metadata(&path).unwrap().permissions();
            let mut protected = original.clone();
            protected.set_readonly(true);
            snapshot(&guard, None, TEAM).unwrap();
            fs::set_permissions(&path, protected).unwrap();
            assert_eq!(guard.finish_read().unwrap_err().code, Some(ERR_CONFIG_STALE));
            guard.reset();
            assert!(bind(&guard, NEW).is_err());
            guard.reset();
            assert!(!root.0.join(TXN).exists());
            assert_eq!(fs::read(&path).unwrap(), OLD);
            fs::set_permissions(&path, original).unwrap();

            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Foundation::LocalFree;
            use windows_sys::Win32::Security::Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorA, SDDL_REVISION_1,
            };
            use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SetFileSecurityW};
            use windows_sys::Win32::Storage::FileSystem::DELETE;
            let name = wide(&path).unwrap();
            let set = |sddl: &str| {
                assert!(sddl.ends_with('\0'));
                let mut acl = std::ptr::null_mut();
                // SAFETY: both pointers are NUL terminated. The converted
                // descriptor is owned until the SetFileSecurityW call ends.
                unsafe {
                    assert_ne!(ConvertStringSecurityDescriptorToSecurityDescriptorA(
                        sddl.as_ptr(), SDDL_REVISION_1, &mut acl, std::ptr::null_mut(),
                    ), 0);
                    let ok = SetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION, acl);
                    LocalFree(acl.cast());
                    assert_ne!(ok, 0);
                }
            };
            let original = String::from_utf8(crate::update::user_dacl().unwrap()).unwrap();
            let sid = original.strip_prefix("D:P(A;;GA;;;").unwrap().strip_suffix(")\0").unwrap();
            snapshot(&guard, None, TEAM).unwrap();
            set(&format!("D:P(D;;0x2;;;{sid})(A;;GA;;;{sid})\0"));
            assert_eq!(guard.finish_read().unwrap_err().code, Some(ERR_CONFIG_STALE));
            guard.reset();
            assert!(File::options().access_mode(DELETE).open(&path).is_ok());
            assert!(open(&path, true).is_err());
            assert!(bind(&guard, NEW).is_err());
            guard.reset();
            assert_eq!(fs::read(&path).unwrap(), OLD);
            assert!(!root.0.join(TXN).exists());
            set(&original);
        }
        assert!(check_writable(&path).unwrap() == id);
        bind(&guard, NEW).unwrap();
        assert!(check_writable(&path).unwrap().is_some());
        assert_eq!(fs::read(&path).unwrap(), NEW);
    }

    #[test]
    fn interrupted_sync_retries() {
        let root = Root::new();
        let guard = lock(&root.0, true).unwrap();
        bind(&guard, OLD).unwrap();
        let path = root.0.join(TEAM);
        // Fail after publishing E and again after renaming the rollback
        // image. Replay now sees desired E but must still sync its parent.
        FAIL_SYNC.with(|fail| fail.replace(Some((path.clone(), 3))));
        assert_eq!(bind(&guard, NEW).unwrap_err().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
        assert_eq!(fs::read(&path).unwrap(), OLD);
        assert_eq!(recover(&guard, None).unwrap_err().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
        assert!(root.0.join(TXN).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            assert_eq!(recover(&guard, None).unwrap_err().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        recover(&guard, None).unwrap();
        recover(&guard, None).unwrap();
        assert!(!root.0.join(TXN).exists());
        assert!(check_writable(&path).unwrap().is_some());
        let before = check_writable(&path).unwrap();
        SWAP_AFTER_VERIFY.with(|swap| swap.replace(Some(path.clone())));
        assert_eq!(bind(&guard, NEW).unwrap_err().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
        assert!(check_writable(&path).unwrap() != before);
        assert_eq!(fs::read(&path).unwrap(), OLD);
        assert!(recover(&guard, None).is_err());
        assert!(root.0.join(TXN).exists());
    }

    #[tokio::test]
    async fn shared_target_process_barrier() {
        use std::process::Command;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        const CHILD: &str = "REF_TEST_SUBSCRIPTION_WRITER_ROOT";
        if let Some(root) = std::env::var_os(CHILD) {
            let dir = PathBuf::from(root);
            let name = fs::read_to_string(dir.join("target-name")).unwrap();
            let guard = lock(&dir, true).unwrap();
            assert!(resolve_profile(&dir, None, &name).is_ok());
            bind_file(&guard, &name, NEW).unwrap();
            panic!("missed the rename boundary");
        }

        for external in [false, true] {
            let a = Root::new();
            let b = Root::new();
            let shared = Root::new();
            let path = if external { shared.0.join("shared.json") } else { a.0.join(TEAM) };
            let absolute = path.to_str().unwrap();
            let name = if external { absolute } else { TEAM };
            bind_file(&lock(&a.0, true).unwrap(), name, OLD).unwrap();
            fs::write(a.0.join("target-name"), name).unwrap();
            let manifest = ProfileManifest { active: Some(absolute.into()), ..Default::default() };
            fs::write(b.0.join(PROFILES_FILE), encode(&manifest).unwrap()).unwrap();
            let mut opts = crate::HubOptions::new(b.0.join("data"));
            opts.config_dir = Some(b.0.clone());
            opts.home = None;
            let calls = Arc::new(AtomicUsize::new(0));
            let loaded = calls.clone();
            let config = b.0.clone();
            opts.config_loader = Arc::new(move |cwd| {
                loaded.fetch_add(1, Ordering::SeqCst);
                ref_config::load_in(None, std::slice::from_ref(&config), Some(cwd), cwd, &|_| None)
            });
            let hub = crate::Hub::new(opts);
            assert!(hub.try_load_config(&b.0).is_ok());
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "subscription_store::tests::shared_target_process_barrier"])
                .env(CHILD, &a.0)
                .env("REF_TEST_STORE_POINT", "installed")
                .env("REF_TEST_STORE_PATH", resolve_profile(&a.0, None, name).unwrap().path)
                .env("REF_TEST_STORE_GATE", &a.0)
                .spawn().unwrap();
            let until = Instant::now() + Duration::from_secs(10);
            while !a.0.join("paused").exists() {
                assert!(child.try_wait().unwrap().is_none() && Instant::now() < until);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(fs::read(&path).unwrap(), NEW);
            assert!(hub.try_load_config(&b.0).is_err());
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            let cwd = b.0.to_string_lossy().into_owned();
            assert!(config_files::get_config_files(&hub, Some(absolute.into()), cwd.clone()).await.is_err());
            assert!(config_files::save_config_file(
                &hub, absolute.into(), "{}".into(), cwd.clone(), None, vec![],
            ).await.is_err());
            assert!(config_files::delete_config_file(&hub, absolute.into(), cwd, None).await.is_err());
            assert_eq!(fs::read(&path).unwrap(), NEW);
            assert_eq!(fs::read(b.0.join(PROFILES_FILE)).unwrap(), encode(&manifest).unwrap());
            child.kill().unwrap();
            child.wait().unwrap();
            // v1 cannot identify a dead foreign publisher. Recover its own
            // root first; only the live-process barrier is asserted above.
            for _ in 0..2 {
                let guard = lock_read(&a.0).unwrap();
                recover(&guard, None).unwrap();
                assert_eq!(fs::read(&path).unwrap(), OLD);
                assert!(!a.0.join(TXN).exists());
            }
            assert!(hub.try_load_config(&b.0).is_ok());
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        }
    }

    #[test]
    fn migration_and_aliases() {
        let root = Root::new();
        let dir = &root.0;
        assert!(lock(dir, false).is_err());
        let empty = lock_read(dir).unwrap();
        empty.finish_read().unwrap();
        assert!(!dir.join(LOCK).exists());
        let guard = lock(dir, true).unwrap();
        assert!(empty.finish_read().is_err());
        let path = dir.join(TEAM);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, OLD).unwrap();
        let mut manifest = ProfileManifest { subscriptions: vec![spec()], ..Default::default() };
        fs::write(dir.join(PROFILES_FILE), encode(&manifest).unwrap()).unwrap();
        let row = serde_json::json!({"content_sha256": sha256(OLD), "etag":"legacy", "last_modified":"legacy"});
        let legacy = encode(&BTreeMap::from([(TEAM, row)])).unwrap();
        let state_path = dir.join(SUBSCRIPTIONS_STATE_FILE);
        create_private(&state_path).unwrap().write_all(&legacy).unwrap();
        assert!(snapshot(&guard, None, TEAM).unwrap().record().is_none());
        assert!(fs::read(&state_path).unwrap() == legacy);
        recover(&guard, None).unwrap();
        let snap = snapshot(&guard, None, TEAM).unwrap();
        let state = snap.state.as_ref().unwrap();
        assert!(state.etag.is_none() && state.last_modified.is_none());
        assert!(snap.record().unwrap().patch.0.is_empty());
        assert!(snap.status == Some(EditStatus::Ready));
        assert!(snapshot(&guard, None, path.to_str().unwrap()).is_err());
        assert!(snapshot(&guard, Some(dir), "~/profiles/team.json").is_err());
        let alias = dir.join("alias.json");
        fs::hard_link(&path, &alias).unwrap();
        assert!(snapshot(&guard, None, "alias.json").is_err());
        fs::remove_file(alias).unwrap();
        manifest.subscriptions[0].url = "https://other.invalid".to_owned();
        fs::write(dir.join(PROFILES_FILE), encode(&manifest).unwrap()).unwrap();
        recover(&guard, None).unwrap();
        assert!(snapshot(&guard, None, TEAM).unwrap().status == Some(EditStatus::Damaged));
        let mut states = table(&read(&state_path, MAX_STATES, true).unwrap()).unwrap();
        let row = states.get_mut(TEAM).unwrap();
        let mut json: serde_json::Value = serde_json::from_str(row.get()).unwrap();
        json.as_object_mut().unwrap().remove("record");
        *row = serde_json::value::to_raw_value(&json).unwrap();
        let damaged = encode(&states).unwrap();
        fs::write(&state_path, &damaged).unwrap();
        recover(&guard, None).unwrap();
        assert!(snapshot(&guard, None, TEAM).unwrap().record().is_none());
        assert!(fs::read(state_path).unwrap() == damaged);
    }

    #[test]
    fn unknown_entry_survives_other_commits() {
        let root = Root::new();
        let guard = lock(&root.0, true).unwrap();
        let path = root.0.join(SUBSCRIPTIONS_STATE_FILE);
        let unknown = r#"{"schema": 42, "future": 123456789012345678901234567890}"#;
        let initial = format!("{{\"other.json\":{unknown}}}");
        create_private(&path).unwrap().write_all(initial.as_bytes()).unwrap();
        bind(&guard, OLD).unwrap();
        let states = table(&read(&path, MAX_STATES, true).unwrap()).unwrap();
        assert!(states["other.json"].get() == unknown);
        assert!(read_states(&root.0).unwrap().contains_key(TEAM));
        fs::write(&path, b"{").unwrap();
        assert!(bind(&guard, NEW).is_err());
        assert!(fs::read(path).unwrap() == b"{");
        assert!(fs::read(root.0.join(TEAM)).unwrap() == OLD);
    }

    fn gated(test: &str, point: &str, dir: &Path, path: &Path) -> std::process::Child {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact").arg(format!("subscription_store::tests::{test}"))
            .env("REF_TEST_STORE_POINT", point)
            .env("REF_TEST_STORE_PATH", path)
            .env("REF_TEST_STORE_GATE", dir)
            .spawn().unwrap();
        let until = Instant::now() + Duration::from_secs(15);
        while !dir.join("paused").exists() {
            assert!(child.try_wait().unwrap().is_none() && Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        child
    }

    #[test]
    fn killed_decisions_and_interrupted_repair() {
        if let Some(root) = std::env::var_os("REF_TEST_STORE_GATE") {
            let dir = PathBuf::from(root);
            let guard = lock(&dir, true).unwrap();
            if dir.join(TXN).exists() {
                recover(&guard, None).unwrap();
            } else {
                bind(&guard, NEW).unwrap();
            }
            panic!("missed the requested decision boundary");
        }
        for point in ["prepared", "installed", "committed", "cleanup", "clean"] {
            let root = Root::new();
            let dir = &root.0;
            let path = dir.join(TEAM);
            bind(&lock(dir, true).unwrap(), OLD).unwrap();
            let kill = |point: &str, target: &Path| {
                let mut child = gated("killed_decisions_and_interrupted_repair", point, dir, target);
                child.kill().unwrap();
                child.wait().unwrap();
                fs::remove_file(dir.join("paused")).unwrap();
            };
            if point == "installed" {
                let target = resolve_profile(dir, None, TEAM).unwrap().path;
                kill(point, &target);
                assert_eq!(fs::read(&path).unwrap(), NEW);
                kill("repaired", &target);
            } else {
                kill(point, dir);
            }
            let expected = if matches!(point, "prepared" | "installed") { OLD } else { NEW };
            for _ in 0..2 {
                let guard = lock_read(dir).unwrap();
                recover(&guard, None).unwrap();
                let snap = snapshot(&guard, None, TEAM).unwrap();
                assert_eq!(snap.status, Some(EditStatus::Ready));
                assert_eq!(snap.effective.as_deref(), Some(expected));
                assert!(!dir.join(TXN).exists());
            }
        }
    }

    fn private_root() -> Root {
        let root = Root(std::env::temp_dir().join(format!("ref-store-{}", token())));
        directory(&root.0, true).unwrap();
        check_parent(&root.0).unwrap();
        root
    }

    fn ordered_parents() -> [Root; 2] {
        let mut roots = [private_root(), private_root()];
        roots.sort_by_key(|root| directory_id(&root.0).unwrap());
        assert!(directory_id(&roots[0].0).unwrap() < directory_id(&roots[1].0).unwrap());
        for root in &roots {
            create_private(&root.0.join(PARENT_LOCK)).unwrap();
        }
        roots
    }

    #[tokio::test]
    async fn added_parent_cannot_lose_its_first_lock() {
        const PENDING: &[u8] = br#"{"$name":"pending-label","model":"p/pending-model"}"#;
        const PUBLISHED: &[u8] = br#"{"$name":"committed","model":"p/done"}"#;
        if let Some(root) = std::env::var_os("REF_TEST_STORE_GATE") {
            let dir = PathBuf::from(root);
            let case = fs::read_to_string(dir.join("case")).unwrap();
            let mut opts = crate::HubOptions::new(dir.join("data"));
            opts.config_dir = Some(dir.clone());
            opts.home = None;
            let hub = crate::Hub::new(opts);
            let result = config_files::get_config_files(
                &hub, Some("other.json".into()), dir.to_string_lossy().into_owned(),
            ).await;
            match case.as_str() {
                "busy" | "publish" => {
                    let value = result.unwrap();
                    assert!(!value.to_string().contains("pending-"));
                    let info: ref_proto::ConfigFilesInfo = serde_json::from_value(value).unwrap();
                    assert_eq!(info.selected_file, "other.json");
                    assert_eq!(info.raw_text.as_bytes(), OLD);
                    assert!(info.files.iter().any(|row| row.file == "other.json" && row.active));
                    if case == "busy" {
                        assert_eq!(info.files.len(), 1);
                        assert!(info.warnings.iter().any(|w| w == "Config profile unavailable."));
                        assert!(!info.warnings.iter().any(|w| w.contains("candidate.json")));
                    } else {
                        let row = info.files.iter().find(|row| row.is_external).unwrap();
                        assert_eq!(row.label.as_deref(), Some("committed"));
                        assert!(row.summary.contains("p/done"));
                        assert_eq!(row.size, PUBLISHED.len() as u64);
                    }
                }
                "missing" | "replace" | "old-parent" => {
                    // A successful list, even one without a candidate row, is
                    // not a safe response to a lost or replaced lock.
                    let Err(err) = result else { panic!("returned a list after lock loss") };
                    assert!(err == stale() || err == unavailable());
                }
                _ => unreachable!(),
            }
            fs::write(dir.join("checked"), case).unwrap();
            return;
        }

        for case in ["missing", "replace", "busy", "publish", "old-parent"] {
            let [low, high] = ordered_parents();
            let dir = &high.0;
            let lock = low.0.join(PARENT_LOCK);
            let mut writer = Some(acquire(&lock, false, true).unwrap());
            let q = low.0.join("candidate.json");
            fs::write(&q, PENDING).unwrap();
            let manifest = ProfileManifest {
                active: Some("other.json".into()),
                files: vec![q.to_str().unwrap().into()],
                ..Default::default()
            };
            fs::write(dir.join(PROFILES_FILE), encode(&manifest).unwrap()).unwrap();
            fs::write(dir.join("other.json"), OLD).unwrap();
            fs::write(dir.join("case"), case).unwrap();
            let mut child = gated("added_parent_cannot_lose_its_first_lock", "relock", dir, dir);
            let target = if case == "old-parent" { dir.join(PARENT_LOCK) } else { lock.clone() };
            let saved = target.with_file_name("previous-lock");
            let original = file_id(&File::open(&target).unwrap(), true).unwrap();
            let move_lock = matches!(case, "missing" | "replace" | "old-parent");
            if move_lock {
                if let Err(err) = fs::rename(&target, &saved) {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("{case} lock displacement unverified: {err}");
                }
                if case != "missing" {
                    create_private(&target).unwrap();
                }
            } else if case == "publish" {
                fs::write(&q, PUBLISHED).unwrap();
                drop(writer.take());
            }
            fs::write(dir.join("release"), b"go").unwrap();
            let until = Instant::now() + Duration::from_secs(15);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() >= until {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("{case} reader timed out");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(child.wait().unwrap().success(), "{case}");
            assert_eq!(fs::read_to_string(dir.join("checked")).unwrap(), case);
            if move_lock {
                assert!(file_id(&File::open(saved).unwrap(), true).unwrap() == original);
                if case == "missing" {
                    assert!(metadata(&target).unwrap().is_none());
                } else {
                    assert!(file_id(&File::open(target).unwrap(), true).unwrap() != original);
                }
            }
            assert_eq!(fs::read(&q).unwrap(), if case == "publish" { PUBLISHED } else { PENDING });
            assert_eq!(fs::read(dir.join(PROFILES_FILE)).unwrap(), encode(&manifest).unwrap());
            drop(writer);
        }
    }

    #[test]
    fn reverse_parent_upgrades_follow_file_id_order() {
        use std::sync::mpsc;

        let [low, high] = ordered_parents();
        let l = directory_id(&low.0).unwrap();
        let h = directory_id(&high.0).unwrap();
        let a = private_root();
        let b = private_root();
        let jobs = [
            (&a.0, high.0.join("a.json"), low.0.join("aq.json")),
            (&b.0, low.0.join("b.json"), high.0.join("bq.json")),
        ];
        for (root, e, q) in &jobs {
            bind_file(&lock(root, true).unwrap(), e.to_str().unwrap(), OLD).unwrap();
            fs::write(q, OLD).unwrap();
        }
        let timeout = Duration::from_secs(10);
        let workers = jobs.each_ref().map(|(root, e, q)| {
            let root = root.to_path_buf();
            let e = e.to_str().unwrap().to_owned();
            let q = q.to_str().unwrap().to_owned();
            let (ready, wait_ready) = mpsc::channel();
            let (release, wait_release) = mpsc::channel();
            let (done, wait_done) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                let guard = lock(&root, true).unwrap();
                PARENT_TRACE.with(|trace| trace.replace(Some(Vec::new())));
                for file in [&e, &q] {
                    assert_eq!(snapshot(&guard, None, file).unwrap().effective.as_deref(), Some(OLD));
                }
                ready.send(()).unwrap();
                wait_release.recv_timeout(timeout).unwrap();
                bind_file(&guard, &e, NEW).unwrap();
                let trace = PARENT_TRACE.with(|trace| trace.take().unwrap());
                drop(guard);
                done.send(()).unwrap();
                trace
            });
            (wait_ready, release, wait_done, worker)
        });
        for (ready, ..) in &workers {
            ready.recv_timeout(timeout).unwrap();
        }
        for (_, release, ..) in &workers {
            release.send(()).unwrap();
        }
        let [a_trace, b_trace] = workers.map(|(_, _, done, worker)| {
            done.recv_timeout(timeout).unwrap();
            worker.join().unwrap()
        });
        assert!(a_trace == [(h, false), (l, false), (h, false), (l, false), (h, true)]);
        assert!(b_trace == [(l, false), (h, false), (l, true), (h, false)]);
        for (root, e, q) in jobs {
            let guard = lock_read(root).unwrap();
            let snap = snapshot(&guard, None, e.to_str().unwrap()).unwrap();
            assert_eq!(snap.status, Some(EditStatus::Ready));
            assert_eq!(snap.effective.as_deref(), Some(NEW));
            assert_eq!(snap.record().unwrap().base.as_bytes(), NEW);
            assert_eq!(fs::read(q).unwrap(), OLD);
            assert!(!root.join(TXN).exists());
            guard.finish_read().unwrap();
        }
    }

    #[test]
    fn candidate_survives_relock() {
        if let Some(root) = std::env::var_os("REF_TEST_STORE_GATE") {
            let dir = PathBuf::from(root);
            let guard = lock(&dir, true).unwrap();
            let snap = snapshot(&guard, None, TEAM).unwrap();
            let q = snapshot(&guard, None, "other/q.json").unwrap();
            let plan = CommitPlan {
                manifest: ProfileManifest { active: Some(q.file), ..Default::default() },
                state: None, effective: None,
            };
            assert_eq!(commit(&guard, &snap, plan).unwrap_err().code, Some(ERR_CONFIG_STALE));
            return;
        }
        for replacement in [Some(OLD), Some(NEW), None] {
            let root = Root::new();
            let dir = &root.0;
            bind(&lock(dir, true).unwrap(), OLD).unwrap();
            let q = dir.join("other/q.json");
            fs::create_dir(q.parent().unwrap()).unwrap();
            fs::write(&q, OLD).unwrap();
            let before = [PROFILES_FILE, SUBSCRIPTIONS_STATE_FILE, TEAM].map(|p| fs::read(dir.join(p)).unwrap());
            let mut child = gated("candidate_survives_relock", "relock", dir, dir);
            fs::rename(&q, q.with_extension("old")).unwrap();
            if let Some(bytes) = replacement {
                fs::write(&q, bytes).unwrap();
            }
            fs::write(dir.join("release"), b"go").unwrap();
            assert!(child.wait().unwrap().success());
            assert_eq!(before, [PROFILES_FILE, SUBSCRIPTIONS_STATE_FILE, TEAM].map(|p| fs::read(dir.join(p)).unwrap()));
            assert!(!dir.join(TXN).exists());
        }
    }

    #[test]
    fn pending_precedes_lock_error() {
        if let Some(root) = std::env::var_os("REF_TEST_STORE_GATE") {
            let dir = PathBuf::from(root);
            assert_eq!(lock_read(&dir).err().unwrap().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
            return;
        }
        let root = Root::new();
        let dir = &root.0;
        let txn = dir.join(TXN);
        let path = dir.join(LOCK);
        let state = dir.join(SUBSCRIPTIONS_STATE_FILE);
        create_private(&state).unwrap().write_all(b"{}").unwrap();
        create_private(&txn).unwrap().write_all(b"pending").unwrap();
        let check = || {
            for result in [lock_read(dir), lock(dir, true), lock(dir, false)] {
                assert_eq!(result.err().unwrap().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
            }
            assert_eq!(fs::read(&txn).unwrap(), b"pending");
            assert_eq!(fs::read(&state).unwrap(), b"{}");
        };
        check();
        assert!(!path.exists());
        fs::create_dir(&path).unwrap();
        check();
        fs::remove_dir(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            symlink(&state, &path).unwrap();
            check();
            fs::remove_file(&txn).unwrap();
            assert_eq!(lock_read(dir).err().unwrap().code, Some(ERR_CONFIG_UNAVAILABLE));
            create_private(&txn).unwrap().write_all(b"pending").unwrap();
            fs::remove_file(&path).unwrap();
            create_private(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            check();
            // SAFETY: geteuid has no preconditions.
            if unsafe { libc::geteuid() } != 0 {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
                check();
            }
            fs::remove_file(&path).unwrap();
        }
        create_private(&path).unwrap();
        let mut child = gated("pending_precedes_lock_error", "upgrade", dir, &path);
        fs::rename(&path, dir.join("previous-lock")).unwrap();
        create_private(&path).unwrap();
        fs::write(dir.join("release"), b"go").unwrap();
        assert!(child.wait().unwrap().success());
        let guard = lock(dir, true).unwrap();
        fs::rename(&path, dir.join("lost-lock")).unwrap();
        create_private(&path).unwrap();
        assert_eq!(recover(&guard, None).unwrap_err().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
        assert_eq!(guard.finish_read().unwrap_err().code, Some(ERR_CONFIG_COMMIT_UNKNOWN));
        assert_eq!(fs::read(txn).unwrap(), b"pending");
        assert_eq!(fs::read(state).unwrap(), b"{}");
    }

    #[tokio::test]
    async fn damaged_decision_blocks_config_loader() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = Root::new();
        let guard = lock(&root.0, true).unwrap();
        bind(&guard, OLD).unwrap();
        drop(guard);
        let mut opts = crate::HubOptions::new(root.0.join("data"));
        opts.home = None;
        opts.config_dir = Some(root.0.clone());
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        opts.config_loader = Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            let mut cfg = ref_config::Config::default();
            cfg.warnings.push("PRIVATE_VALUE".to_string());
            cfg
        });
        let hub = crate::Hub::new(opts);
        let cfg = hub.try_load_config(&root.0).unwrap();
        assert!(!cfg.warnings.join("").contains("PRIVATE_VALUE"));
        let path = root.0.join(TXN);
        create_private(&path).unwrap().write_all(b"torn").unwrap();
        let failed = crate::start(hub.opts.clone(), "127.0.0.1", 0, crate::ws::Auth {
            token: "fixture".into(), ..Default::default()
        }).await;
        assert_eq!(failed.err().unwrap().to_string(), unknown().message);
        assert!(hub.try_load_config(&root.0).is_err());
        assert!(fs::read(path).unwrap() == b"torn");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fetch_sequence_does_not_invalidate_edits_or_rewrite_effective() {
        let root = Root::new();
        let guard = lock(&root.0, true).unwrap();
        bind(&guard, OLD).unwrap();
        let mut snap = snapshot(&guard, None, TEAM).unwrap();
        let mut state = snap.state.clone().unwrap();
        state.fetch_seq += 1;
        let plan = CommitPlan {
            manifest: snap.manifest.clone(),
            state: Some(state.clone()),
            effective: snap.effective.clone(),
        };
        commit(&guard, &snap, plan).unwrap();
        let updated = snapshot(&guard, None, TEAM).unwrap();
        assert!(!snap.same_target(&updated));
        snap.state = Some(state);
        assert!(snap.same_target(&updated));
        fs::write(root.0.join(TEAM), NEW).unwrap();
        assert_eq!(snapshot(&guard, None, TEAM).err().unwrap().code, Some(ERR_CONFIG_STALE));
        drop(guard);
        let guard = lock_read(&root.0).unwrap();
        assert!(snapshot(&guard, None, TEAM).unwrap().status == Some(EditStatus::Drift));
    }
}
