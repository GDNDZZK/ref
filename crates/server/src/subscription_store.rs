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

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorA, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE,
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
        let handle = CreateFileW(
            name.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attrs, CREATE_NEW, 0, std::ptr::null_mut(),
        );
        let result = if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(File::from_raw_handle(handle))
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
                #[cfg(windows)]
                let builder = fs::DirBuilder::new();
                match builder.create(part) {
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

fn acquire(path: &Path, create: bool) -> Result<File> {
    check_parent(path.parent().ok_or_else(unavailable)?)?;
    let file = if create {
        match create_private(path) {
            Ok(file) => {
                file.sync_all().map_err(|_| unavailable())?;
                sync_parent(path)?;
                file
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                open(path, true)?.ok_or_else(unavailable)?
            }
            Err(_) => return Err(unavailable()),
        }
    } else {
        open(path, true)?.ok_or_else(unavailable)?
    };
    let id = file_id(&file, true)?;
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(unavailable()),
        }
    }
    require(file_id(&open(path, false)?.ok_or_else(unavailable)?, true)? == id)?;
    Ok(file)
}

pub(crate) struct StoreGuard {
    dir: PathBuf,
    file: Option<File>,
}

impl StoreGuard {
    pub(crate) fn finish_read(&self) -> Result<()> {
        let path = self.dir.join(LOCK);
        match (&self.file, open(&path, false)?) {
            (None, None) => Ok(()),
            (Some(a), Some(b)) if file_id(a, true)? == file_id(&b, true)? => Ok(()),
            _ => Err(stale()),
        }
    }
}

fn check_root(dir: &Path) -> Result<()> {
    config_files::verify_regular_config_dir(dir).map_err(|_| {
        ApiError::coded(ERR_CONFIG_UNAVAILABLE, "Config directory must be a regular directory.")
    })?;
    directory(dir, false)
}

pub(crate) fn lock(dir: &Path, create: bool) -> Result<StoreGuard> {
    check_root(dir)?;
    if create {
        directory(dir, true)?;
    }
    let file = acquire(&dir.join(LOCK), create)?;
    Ok(StoreGuard { dir: dir.to_owned(), file: Some(file) })
}

/// Never create a config directory for a read. A cooperative writer creates
/// LOCK before changing anything and never removes it. If no lock or manifest
/// exists, the second check after loading closes the first-write race.
pub(crate) fn lock_read(dir: &Path) -> Result<StoreGuard> {
    check_root(dir)?;
    for name in [LOCK, TXN, PROFILES_FILE] {
        if metadata(&dir.join(name))?.is_some() {
            return lock(dir, true);
        }
    }
    Ok(StoreGuard { dir: dir.to_owned(), file: None })
}

pub(crate) fn cleanup(dir: &Path) {
    if check_root(dir).is_ok()
        && fs::read_dir(dir).is_ok_and(|mut it| {
            it.any(|e| e.is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".tmp.json")))
        })
        && let Ok(_guard) = lock(dir, true)
        && matches!(metadata(&dir.join(TXN)), Ok(None))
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
        tail.push(root.file_name().ok_or_else(unavailable)?);
        root = root.parent().ok_or_else(unavailable)?;
    }
    let mut real = dunce::canonicalize(root).map_err(|_| unavailable())?;
    real.extend(tail.into_iter().rev());
    Ok(real)
}

fn bound(
    dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    target: &ResolvedProfile,
) -> Result<Option<SubscriptionSpec>> {
    let mut found = None;
    let real = canonical(&target.path)?;
    for spec in &manifest.subscriptions {
        let Ok(other) = resolve_profile(dir, home, &spec.file) else { continue };
        if other.state_key == target.state_key {
            require(found.is_none())?;
            found = Some(spec.clone());
        } else if let Ok(alias) = canonical(&other.path) {
            let same = alias == real || alias.to_string_lossy().to_lowercase()
                == real.to_string_lossy().to_lowercase();
            require(!same)?;
        }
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
    file.take(max as u64 + 1).read_to_end(&mut bytes).map_err(|_| unavailable())?;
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
        patch::parse(&c.raw).map_err(|_| unavailable())?;
        for id in &record.blocked {
            require(ids.remove(id.as_str()))?;
        }
    } else {
        require(record.blocked.is_empty() && !record.trust_required)?;
    }
    let base = patch::parse(&record.base).map_err(|_| unavailable())?;
    let result = patch::apply(&base, &record.patch).map_err(|_| unavailable())?;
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
    if metadata(&dir.join(TXN))?.is_some() {
        return Err(unknown());
    }
    let target = resolve_profile(dir, home, file)?;
    check_path(&target.path)?;
    let manifest_image = read(&dir.join(PROFILES_FILE), MAX_MANIFEST, false)?;
    let manifest = manifest(&manifest_image)?;
    let spec = bound(dir, home, &manifest, &target)?;
    let effective = read(&target.path, MAX_LOCAL, false)?;
    let states = read(&dir.join(SUBSCRIPTIONS_STATE_FILE), MAX_STATES, true).and_then(|image| {
        let mut rows = table(&image)?;
        Ok((Some(stamp(&image)), rows.remove(&target.state_key)))
    });
    let (state_stamp, row) = states.unwrap_or_default();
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
    guard.finish_read()?;
    Ok(snap)
}

pub(crate) fn migrate(snap: &Snapshot) -> Result<Record> {
    let spec = snap.spec.as_ref().ok_or_else(unavailable)?;
    let state = snap.state.as_ref().ok_or_else(unavailable)?;
    require(state.schema == 0 && state.record.is_none() && state.fetch_seq == 0)?;
    let bytes = snap.effective.as_deref().ok_or_else(unavailable)?;
    require(bytes.len() <= 2 * MIB && state.content_sha256.as_ref() == Some(&sha256(bytes)))?;
    let raw = std::str::from_utf8(bytes).map_err(|_| unavailable())?;
    patch::parse(raw).map_err(|_| unavailable())?;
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

fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path.parent().ok_or_else(unavailable)?)
        .and_then(|d| d.sync_all())
        .map_err(|_| unavailable())?;
    // Windows publishes using MOVEFILE_WRITE_THROUGH instead of fsync(dir).
    #[cfg(windows)]
    let _ = path;
    boundary();
    Ok(())
}

#[cfg(windows)]
fn replace(source: &Path, target: &Path) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let source = wide(source).map_err(|_| unavailable())?;
    let target = wide(target).map_err(|_| unavailable())?;
    // SAFETY: both paths are NUL terminated and live until the call returns.
    require(unsafe {
        MoveFileExW(
            source.as_ptr(), target.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        ) != 0
    })
}

#[cfg(unix)]
fn replace(source: &Path, target: &Path) -> Result<()> {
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
        let path = target.with_file_name(format!(".ref-subscriptions.{}", token()));
        let mut file = create_private(&path).map_err(|_| unavailable())?;
        let stage = Self { path, id: file_id(&file, true)? };
        boundary();
        file.write_all(bytes).map_err(|_| unavailable())?;
        boundary();
        file.sync_all().map_err(|_| unavailable())?;
        boundary();
        Ok(stage)
    }

    fn publish(&self, target: &Path, bytes: &[u8]) -> Result<()> {
        let parent = target.parent().ok_or_else(unavailable)?;
        directory(parent, false)?;
        check_parent(parent)?;
        let check = read(&self.path, bytes.len(), true)?.ok_or_else(unavailable)?;
        require(check.id == self.id && check.bytes == bytes)?;
        replace(&self.path, target)?;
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

    fn install(&self, path: &Path, index: usize, forward: bool, stage: Option<&Stage>) -> Result<()> {
        let current = read(path, LIMITS[index], index == 1)?;
        let desired = self.side(forward);
        if &current == desired {
            return Ok(());
        }
        if &current != self.side(!forward) {
            return Err(stale());
        }
        if let Some(image) = desired {
            let stage = stage.ok_or_else(unavailable)?;
            require(stage.id == image.id)?;
            stage.publish(path, &image.bytes)?;
        } else {
            fs::remove_file(path).map_err(|_| unavailable())?;
            boundary();
            sync_parent(path)?;
        }
        require(&read(path, LIMITS[index], index == 1)? == desired)
    }
}

fn paths(dir: &Path, target: &ResolvedProfile) -> [PathBuf; 3] {
    [target.path.clone(), dir.join(SUBSCRIPTIONS_STATE_FILE), dir.join(PROFILES_FILE)]
}

fn location(dir: &Path, target: &ResolvedProfile) -> Result<String> {
    Ok(sha256(&encode(&(canonical(dir)?, canonical(&target.path)?))?))
}

// The same external file may be referenced by more than one config root. A
// separate, common parent lock (always acquired second) serializes publishers.
fn publisher(target: &ResolvedProfile, changing: bool, create: bool) -> Result<Option<File>> {
    if !changing {
        return Ok(None);
    }
    let parent = target.path.parent().ok_or_else(unavailable)?;
    directory(parent, create)?;
    if let Some(meta) = metadata(&target.path)? {
        require(!meta.permissions().readonly())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid has no preconditions. Never replace another user's file.
            require(meta.uid() == unsafe { libc::geteuid() })?;
        }
    }
    acquire(&parent.join(".ref-subscriptions.lock"), create).map(Some)
}

impl Journal {
    fn load(dir: &Path) -> Result<Option<(Self, Stamp)>> {
        let image = read(&dir.join(TXN), MAX_LOG, true)?;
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
        serde_json::to_writer(&mut bytes, self).map_err(|_| unavailable())?;
        require(bytes.len() <= MAX_LOG)?;
        let digest = Sha256::digest(&bytes[32..]);
        bytes[..32].copy_from_slice(&digest);
        let stage = Stage::write(&path, &bytes)?;
        require(&stamp(&read(&path, MAX_LOG, true)?) == previous)?;
        stage.publish(&path, &bytes)?;
        let expected = Some((stage.id, sha256(&bytes)));
        require(stamp(&read(&path, MAX_LOG, true)?) == expected)?;
        Ok(expected)
    }

    fn clean(dir: &Path, expected: &Stamp) -> Result<()> {
        let path = dir.join(TXN);
        require(&stamp(&read(&path, MAX_LOG, true)?) == expected)?;
        fs::remove_file(&path).map_err(|_| unavailable())?;
        boundary();
        sync_parent(&path)
    }

    fn order(&self, forward: bool) -> [usize; 3] {
        if self.slots[0].side(forward).is_none() { [2, 1, 0] } else { [0, 1, 2] }
    }

    fn verify(&self, paths: &[PathBuf; 3], forward: bool) -> Result<()> {
        for (i, path) in paths.iter().enumerate() {
            require(&read(path, LIMITS[i], i == 1)? == self.slots[i].side(forward))?;
        }
        Ok(())
    }

    fn validate(&self, dir: &Path, home: Option<&Path>, target: &ResolvedProfile) -> Result<()> {
        check_path(&target.path)?;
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

    fn replay(mut self, dir: &Path, home: Option<&Path>, mut saved: Stamp) -> Result<()> {
        let target = resolve_profile(dir, home, &self.file)?;
        self.validate(dir, home, &target)?;
        let _publisher = publisher(&target, self.slots[0].old != self.slots[0].new, false)?;
        let paths = paths(dir, &target);
        // Validate ALL destinations before making even the first repair.
        for (i, path) in paths.iter().enumerate() {
            let current = read(path, LIMITS[i], i == 1)?;
            require(current == self.slots[i].old || current == self.slots[i].new)?;
        }
        let forward = self.committed;
        for i in self.order(forward) {
            let path = &paths[i];
            let current = read(path, LIMITS[i], i == 1)?;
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
            self.slots[i].install(path, i, forward, stage.as_ref())?;
        }
        self.verify(&paths, forward)?;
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
        record.reseal(key, spec)?;
        let bytes = encode(&state)?;
        require(bytes.len() <= MAX_ITEM)?;
        rows.insert(key.clone(), serde_json::from_slice(&bytes).map_err(|_| unavailable())?);
    } else if expected.spec.is_some() {
        require(state.is_none())?;
        rows.remove(key);
    } else {
        require(state == expected.state)?;
        return Ok(original.as_ref().map(|i| i.bytes.clone()));
    }
    let mut bytes = encode(&rows)?;
    bytes.push(b'\n');
    require(bytes.len() <= MAX_STATES && rows.len() <= 4096)?;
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
    guard.finish_read()?;
    require(guard.file.is_some() && metadata(&guard.dir.join(TXN))?.is_none())?;
    let path = guard.dir.join(PROFILES_FILE);
    let original = read(&path, MAX_MANIFEST, false)?;
    require(manifest(&original)?.subscriptions == next.subscriptions)?;
    let bytes = next_manifest(&original, next)?;
    let (slot, stage) = Slot::stage(&path, original, bytes)?;
    slot.install(&path, 2, true, stage.as_ref()).map_err(|_| unknown())
}

pub(crate) fn sensitive_warnings(dir: &Path) -> bool {
    // The loader's warnings may quote untrusted values. On parse failure
    // we cannot safely distinguish a local profile from a subscription.
    !read(&dir.join(PROFILES_FILE), MAX_MANIFEST, false)
        .and_then(|image| manifest(&image))
        .is_ok_and(|m| m.subscriptions.is_empty())
}

pub(crate) fn commit(guard: &StoreGuard, expected: &Snapshot, plan: CommitPlan) -> Result<()> {
    let dir = &guard.dir;
    let home = expected.home.as_deref();
    require(guard.file.is_some())?;
    require(expected.state_stamp.is_some())?;
    guard.finish_read()?;
    let target = resolve_profile(dir, home, &expected.file)?;
    require(target == expected.target && metadata(&dir.join(TXN))?.is_none())?;
    check_path(&target.path)?;
    let publisher = publisher(&target, plan.effective != expected.effective, true)?;
    let paths = paths(dir, &target);
    let effective = read(&paths[0], MAX_LOCAL, false)?;
    let states = read(&paths[1], MAX_STATES, true)?;
    let profiles = read(&paths[2], MAX_MANIFEST, false)?;
    if effective.as_ref().map(|e| e.id) != expected.identity
        || effective.as_ref().map(|e| &e.bytes) != expected.effective.as_ref()
        || expected.state_stamp.as_ref() != Some(&stamp(&states))
        || expected.manifest_stamp != stamp(&profiles)
    {
        return Err(stale());
    }
    let old = manifest(&profiles)?;
    require(old == expected.manifest && bound(dir, home, &old, &target)? == expected.spec)?;
    let next = bound(dir, home, &plan.manifest, &target)?;
    let next_states = next_states(&states, expected, next.as_ref(), plan.state)?;
    let next_profiles = next_manifest(&profiles, &plan.manifest)?;
    require(plan.effective.as_ref().is_none_or(|e| e.len() <= MAX_LOCAL))?;
    let (e, stage_e) = Slot::stage(&paths[0], effective, plan.effective)?;
    let (s, stage_s) = Slot::stage(&paths[1], states, next_states)?;
    let (m, stage_m) = Slot::stage(&paths[2], profiles, next_profiles)?;
    let stages = [stage_e, stage_s, stage_m];
    let mut log = Journal {
        version: VERSION,
        committed: false,
        file: expected.file.clone(),
        location: location(dir, &target)?,
        slots: [e, s, m],
    };
    log.validate(dir, home, &target)?;
    if log.slots.iter().all(|s| s.old == s.new) {
        return Ok(());
    }
    log.verify(&paths, false)?;
    let result = (|| -> Result<()> {
        let prepared = log.publish(dir, &None)?;
        for i in log.order(true) {
            log.slots[i].install(&paths[i], i, true, stages[i].as_ref())?;
        }
        log.verify(&paths, true)?;
        guard.finish_read()?;
        log.committed = true;
        let committed = log.publish(dir, &prepared)?;
        log.verify(&paths, true)?;
        Journal::clean(dir, &committed)
    })();
    drop(publisher);
    if result.is_err() {
        // A failure after rename but before directory sync is ambiguous.
        // Only report ordinary failure after a proven rollback.
        match Journal::load(dir) {
            Ok(Some((txn, saved))) if !txn.committed => {
                txn.replay(dir, home, saved).map_err(|_| unknown())?;
            }
            Ok(None) if !log.committed && log.verify(&paths, false).is_ok() => {}
            _ => return Err(unknown()),
        }
    }
    result
}

pub(crate) fn recover(guard: &StoreGuard, home: Option<&Path>) -> Result<()> {
    guard.finish_read()?;
    if guard.file.is_none() {
        return Ok(());
    }
    let dir = &guard.dir;
    if let Some((txn, saved)) = Journal::load(dir).map_err(|_| unknown())? {
        txn.replay(dir, home, saved).map_err(|_| unknown())?;
    }
    // Migration is best effort for untrusted inputs, never for an uncertain
    // commit. A damaged table must not prevent reading an unrelated local E.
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
    for spec in m.subscriptions {
        let Ok(target) = resolve_profile(dir, home, &spec.file) else { continue };
        let Some(row) = rows.get(&target.state_key) else { continue };
        if !legacy(row) {
            continue;
        }
        let Ok(snap) = snapshot(guard, home, &spec.file) else { continue };
        let Ok(record) = migrate(&snap) else { continue };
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
        commit(guard, &snap, plan)?;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static FAIL_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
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
        let snap = snapshot(guard, None, TEAM)?;
        let mut manifest = snap.manifest.clone();
        let mut spec = spec();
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
        for step in 0..64 {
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
        for stop in 0..48 {
            let root = Root::new();
            let guard = lock(&root.0, true).unwrap();
            bind(&guard, OLD).unwrap();
            assert!(interrupt(stop, || bind(&guard, NEW)));
            if !root.0.join(TXN).exists() || fs::read(root.0.join(TEAM)).unwrap() != NEW {
                continue;
            }
            assert!(snapshot(&guard, None, TEAM).is_err());
            for step in 0..40 {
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
        assert!(snapshot(&guard, None, TEAM).unwrap().status == Some(EditStatus::Drift));
    }
}
