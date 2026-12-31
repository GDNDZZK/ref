//! Crash-safe global config profile management backed by `profiles.json`.

use crate::api::ApiError;
use crate::hub::Hub;
use crate::subscription_patch::{self as patch, PatchError};
use crate::subscription_store::{self as store, CommitPlan, Snapshot, StoreGuard};
use crate::subscriptions::{
    self, FetchOutcome, SUBSCRIPTIONS_STATE_FILE, SubscriptionState, spec_matches_key,
    validate_interval_minutes, validate_subscription_url,
};
use ref_config::{PROFILES_FILE, ProfileManifest, SubscriptionSpec, resolve_profile_path};
use ref_proto::{
    ConfigFileEntry, ConfigFilesInfo, ConfigSubscription, ConfigSubscriptionInput,
    ERR_CONFIG_COMMIT_UNKNOWN, ERR_CONFIG_CONFLICT, ERR_CONFIG_STALE, ERR_CONFIG_TRUST_REQUIRED,
    ERR_CONFIG_UNAVAILABLE, ERR_INVALID_RESET, ERR_NOT_FOUND, EditStatus, ResetTarget,
    SubscriptionEdits,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

pub(crate) const ACTIVE_FILE: &str = "ref.json";
const JSONC_OVERRIDE_FILE: &str = "ref.jsonc";
const BAK_PREFIX: &str = "ref.json.";
const BAK_SUFFIX: &str = ".bak";
const TMP_SUFFIX: &str = ".tmp.json";
const UPDATE_CHECK_FILE: &str = "update-check.json";
const MAX_BACKUP_NUM: u32 = 999_999;
const EMPTY_CONFIG_TEXT: &str = "{}\n";
const LABEL_KEY: &str = "$name";
const ENV_OPEN: &str = "{env:";
const INVALID_UTF8_SUMMARY: &str = "invalid UTF-8";
const INVALID_UTF8_ERROR: &str = "File is not valid UTF-8";
const MAX_SLUG_LEN: usize = 48;
const MAX_GENERATED_PROFILE_ATTEMPTS: u32 = 10_000;

const RESERVED_FILES: &[&str] = &[
    PROFILES_FILE,
    SUBSCRIPTIONS_STATE_FILE,
    "subscriptions.lock",
    "subscriptions.txn",
    UPDATE_CHECK_FILE,
    "opencode.json",
    "opencode.jsonc",
    "config.json",
];

#[cfg(unix)]
const DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const FILE_MODE: u32 = 0o600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedProfile {
    pub(crate) display_file: String,
    pub(crate) state_key: String,
    pub(crate) path: PathBuf,
    pub(crate) is_external: bool,
    pub(crate) auto_discovered: bool,
}

pub(crate) fn effective_home(hub: &Hub) -> Option<&Path> {
    if hub.opts.sandbox_cwd.is_some() {
        None
    } else {
        hub.opts.home.as_deref()
    }
}

/// Removes leftover `*.tmp.json` regular files in `dir` on server startup.
/// Never follows symlinks.
pub(crate) fn cleanup_incomplete(dir: &Path) {
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::debug!("cannot stat config dir {}: {e}", dir.display());
            return;
        }
    };
    let ft = meta.file_type();
    if ft.is_symlink() || !ft.is_dir() {
        tracing::warn!(
            "skipping cleanup on non-regular config dir {}",
            dir.display()
        );
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::debug!("cannot read config dir {}: {e}", dir.display());
            return;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.ends_with(TMP_SUFFIX) {
            continue;
        }
        let path = entry.path();
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(
                "cannot remove incomplete config temp {}: {e}",
                path.display()
            );
        }
    }
}

/// Atomically writes `bytes` to `target` via sibling `<name>.tmp.json` + fsync + rename.
/// Refuses symlinks and non-regular files at both `target` and `<name>.tmp.json`.
pub(crate) fn write_cow_json(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("invalid config path: {}", target.display()))?;
    ensure_config_dir(parent)?;
    reject_non_regular_target(target)?;

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid config file name: {}", target.display()))?;
    let tmp = parent.join(format!("{file_name}{TMP_SUFFIX}"));
    remove_stale_tmp(&tmp)?;

    // A later first subscription must be able to journal this manifest.
    // An inherited Windows ACL cannot be reproduced on rollback.
    #[cfg(windows)]
    let mut file = create_stage(&tmp).map_err(|err| err.message)?;
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        File::options()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&tmp)
            .map_err(|e| format!("cannot create {}: {e}", tmp.display()))?
    };
    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!(
            "cannot rename {} to {}: {e}",
            tmp.display(),
            target.display()
        ));
    }
    #[cfg(unix)]
    if let Ok(dir_file) = std::fs::File::open(parent) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

// A profile can be shared by unrelated roots. The manifest's fixed tmp name
// is NOT suitable here: neither a second save nor startup cleanup may take
// ownership of another writer's unpublished bytes.
struct LocalStage {
    path: PathBuf,
    file: File,
}

#[cfg(unix)]
fn create_stage(path: &Path) -> Result<File, ApiError> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
        .map_err(|_| PatchError::Unavailable.into())
}

#[cfg(windows)]
fn wide_name(path: &Path) -> Result<Vec<u16>, ApiError> {
    use std::os::windows::ffi::OsStrExt;
    let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(PatchError::Unavailable.into());
    }
    name.push(0);
    Ok(name)
}

#[cfg(windows)]
fn create_stage(path: &Path) -> Result<File, ApiError> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{
        GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorA, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ,
    };

    let name = wide_name(path)?;
    let dacl = crate::update::user_dacl().map_err(|_| PatchError::Unavailable)?;
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: both strings are NUL terminated. CreateFileW copies the descriptor
    // before LocalFree; File takes ownership of a successful handle.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorA(
            dacl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(PatchError::Unavailable.into());
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            &attrs,
            CREATE_NEW,
            0,
            std::ptr::null_mut(),
        );
        LocalFree(descriptor);
        if handle == INVALID_HANDLE_VALUE {
            return Err(PatchError::Unavailable.into());
        }
        Ok(File::from_raw_handle(handle))
    }
}

#[cfg(target_os = "macos")]
fn no_inherited_acl(file: &File) -> bool {
    use std::ffi::c_void;
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn acl_get_fd(fd: i32) -> *mut c_void;
        fn acl_get_entry(acl: *mut c_void, index: i32, entry: *mut *mut c_void) -> i32;
        fn acl_free(acl: *mut c_void) -> i32;
    }
    // SAFETY: query the open fd; the entry is borrowed only until acl_free.
    unsafe {
        let acl = acl_get_fd(file.as_raw_fd());
        if acl.is_null() {
            return std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT);
        }
        let mut entry = std::ptr::null_mut();
        let empty = acl_get_entry(acl, 0, &mut entry) == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL);
        acl_free(acl) == 0 && empty
    }
}

// A live handle pins the object through verification and publication. Do not
// use the display-only ProfileIdentity fallback for security decisions.
#[cfg(unix)]
fn local_id(file: &File, private: bool) -> Result<(u64, u64), ApiError> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().map_err(|_| PatchError::Unavailable)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(PatchError::Unavailable.into());
    }
    if private {
        // SAFETY: geteuid has no preconditions. Linux mode 0600 also masks
        // any named group/user permissions inherited from a default ACL.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o7777 != FILE_MODE {
            return Err(PatchError::Unavailable.into());
        }
        #[cfg(target_os = "macos")]
        if !no_inherited_acl(file) {
            return Err(PatchError::Unavailable.into());
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err(PatchError::Unavailable.into());
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn local_id(file: &File, private: bool) -> Result<(u64, u64), ApiError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the input handle is borrowed and info is valid for writes.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || info.nNumberOfLinks != 1
    {
        return Err(PatchError::Unavailable.into());
    }
    if private {
        crate::update::check_private(file).map_err(|_| PatchError::Unavailable)?;
    }
    Ok((
        info.dwVolumeSerialNumber.into(),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

fn local_file(path: &Path, write: bool) -> Result<File, ApiError> {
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
    opts.open(path).map_err(|_| PatchError::Unavailable.into())
}

fn writable_local(path: &Path) -> Result<Option<(u64, u64)>, ApiError> {
    store::check_path(path)?;
    let Some(meta) = regular_metadata_opt(path, "profile")? else {
        return Ok(None);
    };
    if meta.permissions().readonly() {
        return Err(PatchError::Unavailable.into());
    }
    local_id(&local_file(path, true)?, false).map(Some)
}

fn publish_new(source: &Path, target: &Path) -> Result<(), ApiError> {
    #[cfg(unix)]
    let ok = {
        use std::os::unix::ffi::OsStrExt;
        let path = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
        let src = path(source).map_err(|_| PatchError::Unavailable)?;
        let dst = path(target).map_err(|_| PatchError::Unavailable)?;
        // SAFETY: both paths are NUL terminated and live throughout the call.
        #[cfg(target_os = "linux")]
        let ok = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                src.as_ptr(),
                libc::AT_FDCWD,
                dst.as_ptr(),
                libc::RENAME_NOREPLACE,
            ) == 0
        };
        #[cfg(target_os = "macos")]
        let ok = unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_EXCL) == 0 };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let ok = false;
        ok
    };
    #[cfg(windows)]
    let ok = {
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let src = wide_name(source)?;
        let dst = wide_name(target)?;
        // SAFETY: both strings are NUL terminated. No REPLACE_EXISTING flag.
        unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), MOVEFILE_WRITE_THROUGH) != 0 }
    };
    if ok {
        Ok(())
    } else if std::io::Error::last_os_error().kind() == std::io::ErrorKind::AlreadyExists {
        Err(PatchError::Stale.into())
    } else {
        Err(PatchError::Unavailable.into())
    }
}

impl LocalStage {
    fn new(target: &Path) -> Result<Self, ApiError> {
        let token = crate::util::random_hex(32);
        let path = target.with_file_name(format!(".ref-subscriptions.{token}"));
        let file = create_stage(&path)?;
        let stage = Self { path, file };
        stage.reopen()?;
        Ok(stage)
    }

    fn reopen(&self) -> Result<File, ApiError> {
        let named = local_file(&self.path, false)?;
        if local_id(&named, true)? != local_id(&self.file, true)? {
            return Err(PatchError::Stale.into());
        }
        Ok(named)
    }

    fn verify(&self, mut expected: &[u8]) -> Result<(), ApiError> {
        let mut named = self.reopen()?;
        let mut buf = [0; 8192];
        loop {
            let n = named.read(&mut buf).map_err(|_| PatchError::Unavailable)?;
            if n == 0 && expected.is_empty() {
                return Ok(());
            }
            if n == 0 || !expected.starts_with(&buf[..n]) {
                return Err(PatchError::Stale.into());
            }
            expected = &expected[n..];
        }
    }
}

impl Drop for LocalStage {
    fn drop(&mut self) {
        if self.reopen().is_ok() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn write_local_cow(
    target: &Path,
    bytes: &[u8],
    verify: impl FnOnce() -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    let parent = target.parent().ok_or(PatchError::Unavailable)?;
    let original = writable_local(target)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(PatchError::Unavailable)?;
    let legacy = parent.join(format!("{name}{TMP_SUFFIX}"));
    let check_legacy = || -> Result<(), ApiError> {
        if regular_metadata_opt(&legacy, "temporary file")
            .map_err(|_| PatchError::Unavailable)?
            .is_some()
        {
            // A regular stale file may belong to another writer. Reject links
            // (including hard links) but never use or clean this old slot.
            local_id(&local_file(&legacy, false)?, false)?;
        }
        Ok(())
    };
    check_legacy()?;
    ensure_config_dir(parent).map_err(|_| PatchError::Unavailable)?;
    store::check_path(target)?;
    let mut stage = LocalStage::new(target)?;
    stage
        .file
        .write_all(bytes)
        .and_then(|_| stage.file.sync_all())
        .map_err(|_| PatchError::Unavailable)?;
    stage.verify(bytes)?;
    verify()?;
    stage.verify(bytes)?;
    check_legacy()?;
    if writable_local(target)? != original {
        return Err(PatchError::Stale.into());
    }
    stage.reopen()?;
    if original.is_some() {
        std::fs::rename(&stage.path, target).map_err(|_| PatchError::Unavailable)?;
    } else {
        publish_new(&stage.path, target)?;
    }
    #[cfg(unix)]
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| unknown())?;
    if local_id(&local_file(target, false).map_err(|_| unknown())?, true).map_err(|_| unknown())?
        != local_id(&stage.file, true).map_err(|_| unknown())?
    {
        return Err(unknown());
    }
    Ok(())
}

fn ensure_config_dir(dir: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_dir() {
                return Err(format!(
                    "config directory {} must be a regular directory",
                    dir.display()
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Set the mode at creation, not by chmod after a concurrent mkdir.
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(DIR_MODE);
            }
            builder
                .recursive(true)
                .create(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))
        }
        Err(e) => Err(format!("cannot stat {}: {e}", dir.display())),
    }
}

fn reject_non_regular_target(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_file() {
                return Err(format!(
                    "refusing to overwrite non-regular file {}",
                    path.display()
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot stat {}: {e}", path.display())),
    }
}

fn remove_stale_tmp(tmp: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(tmp) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_file() {
                return Err(format!(
                    "refusing to overwrite non-regular temporary file {}",
                    tmp.display()
                ));
            }
            std::fs::remove_file(tmp)
                .map_err(|e| format!("cannot remove stale {}: {e}", tmp.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot stat {}: {e}", tmp.display())),
    }
}

fn normalize_slashes(raw: &str) -> String {
    raw.replace('\\', "/")
}

fn is_reserved_name(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with(TMP_SUFFIX)
        || lower.starts_with(".ref-subscriptions.")
        || RESERVED_FILES
            .iter()
            .any(|reserved| file_name.eq_ignore_ascii_case(reserved))
}

fn reserved_in_root(dir: &Path, path: &Path) -> bool {
    path.strip_prefix(dir).is_ok_and(|relative| {
        relative
            .iter()
            .any(|part| part.to_str().is_some_and(is_reserved_name))
    })
}

// Check the actual spelling too (notably Windows short names). Unsafe paths
// stay unresolved for listing/unregistration; snapshot refuses to open them.
fn check_reserved_path(dir: &Path, path: &Path) -> Result<(), ApiError> {
    if reserved_in_root(dir, path) || reserved_in_root(dir, &normalized_dedup_key(dir, path)) {
        return Err("Reserved config file cannot be used as a profile.".into());
    }
    Ok(())
}

fn is_json_or_jsonc(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    lower.ends_with(".json") || lower.ends_with(".jsonc")
}

fn is_legacy_bak(file_name: &str) -> bool {
    let Some(mid) = file_name
        .strip_prefix(BAK_PREFIX)
        .and_then(|s| s.strip_suffix(BAK_SUFFIX))
    else {
        return false;
    };
    if mid.is_empty() || mid.starts_with('0') || !mid.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    mid.parse::<u32>()
        .is_ok_and(|num| (1..=MAX_BACKUP_NUM).contains(&num))
}

fn has_external_extension(file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    !lower.ends_with(TMP_SUFFIX)
        && (lower.ends_with(".json") || lower.ends_with(".jsonc") || lower.ends_with(".bak"))
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_external_raw(raw: &str) -> bool {
    raw == "~"
        || raw.starts_with("~/")
        || raw.starts_with("~\\")
        || Path::new(raw).is_absolute()
        || has_windows_drive_prefix(raw)
}

/// Validates and normalizes a config profile path (internal relative or external absolute/`~/`).
pub(crate) fn resolve_profile(
    config_dir: &Path,
    home: Option<&Path>,
    raw: &str,
) -> Result<ResolvedProfile, ApiError> {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        return Err("Expected a profile path, not a URL.".into());
    }
    let invalid = || ApiError::from(format!("Invalid config profile path: {raw:?}"));
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(invalid());
    }

    if is_external_raw(trimmed) {
        return resolve_external_profile(config_dir, home, trimmed);
    }

    let slashed = normalize_slashes(trimmed);
    let mut rest = slashed.as_str();
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    if rest.is_empty() || rest.starts_with('/') || rest.ends_with('/') {
        return Err(invalid());
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains(':'))
    {
        return Err(invalid());
    }
    let file_name = *parts.last().ok_or_else(invalid)?;
    if !is_json_or_jsonc(file_name) && !is_legacy_bak(file_name) {
        return Err(invalid());
    }
    let display_file = parts.join("/");
    let path = parts
        .iter()
        .fold(config_dir.to_path_buf(), |acc, p| acc.join(p));
    check_reserved_path(config_dir, &path)?;
    let auto_discovered = parts.len() == 1;
    Ok(ResolvedProfile {
        state_key: display_file.clone(),
        display_file,
        path,
        is_external: false,
        auto_discovered,
    })
}

fn resolve_external_profile(
    config_dir: &Path,
    home: Option<&Path>,
    trimmed: &str,
) -> Result<ResolvedProfile, ApiError> {
    let invalid = || ApiError::from(format!("Invalid external config profile path: {trimmed:?}"));
    let slashed = collapse_slashes(&normalize_slashes(trimmed));
    if slashed == "~" || slashed.ends_with('/') {
        return Err(invalid());
    }
    let is_tilde = slashed.starts_with("~/");
    if is_tilde && home.is_none() {
        return Err(format!(
            "Cannot expand '~' for profile {trimmed:?}: home directory is not configured."
        )
        .into());
    }
    if slashed.split('/').enumerate().any(|(i, p)| {
        p == ".." || (p.contains(':') && !(i == 0 && p.len() == 2 && has_windows_drive_prefix(p)))
    }) {
        return Err(invalid());
    }
    let path = resolve_profile_path(config_dir, home, &slashed);
    if !path.is_absolute() {
        return Err(invalid());
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(invalid)?;
    if file_name.eq_ignore_ascii_case(SUBSCRIPTIONS_STATE_FILE)
        || file_name.eq_ignore_ascii_case(PROFILES_FILE)
        || file_name.eq_ignore_ascii_case(UPDATE_CHECK_FILE)
        || file_name
            .to_ascii_lowercase()
            .starts_with(".ref-subscriptions.")
    {
        return Err("Reserved file cannot be used as a profile.".into());
    }
    if !has_external_extension(file_name) {
        return Err(format!(
            "External config profile must end with .json, .jsonc, or .bak: {trimmed:?}"
        )
        .into());
    }
    check_reserved_path(config_dir, &path)?;
    let display_file = if is_tilde {
        collapse_slashes(&slashed)
    } else {
        normalize_slashes(&path.to_string_lossy())
    };
    let state_key = normalize_slashes(&path.to_string_lossy());
    Ok(ResolvedProfile {
        display_file,
        state_key,
        path,
        is_external: true,
        auto_discovered: false,
    })
}

fn collapse_slashes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_slash = false;
    for ch in s.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            prev_slash = false;
            out.push(ch);
        }
    }
    out
}

pub(crate) fn verify_regular_parents(root: &Path, target: &Path) -> Result<(), ApiError> {
    let Ok(rel) = target.strip_prefix(root) else {
        return Ok(());
    };
    let components: Vec<_> = rel.components().collect();
    if components.len() <= 1 {
        return Ok(());
    }
    let mut cur = root.to_path_buf();
    for comp in &components[..components.len() - 1] {
        cur.push(comp);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                let ft = meta.file_type();
                if ft.is_symlink() || !ft.is_dir() {
                    return Err(format!(
                        "Refusing to traverse non-regular config directory: {}",
                        cur.display()
                    )
                    .into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("Cannot stat {}: {e}", cur.display()).into()),
        }
    }
    Ok(())
}

pub(crate) fn verify_regular_config_dir(dir: &Path) -> Result<bool, ApiError> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_dir() {
                return Err(format!(
                    "Config directory {} must be a regular directory.",
                    dir.display()
                )
                .into());
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Cannot stat {}: {e}", dir.display()).into()),
    }
}

pub(crate) fn regular_metadata_opt(
    path: &Path,
    label: &str,
) -> Result<Option<std::fs::Metadata>, ApiError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() || !ft.is_file() {
                return Err(format!("Refusing to access non-regular config file: {label}").into());
            }
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Cannot stat {label}: {e}").into()),
    }
}

fn regular_metadata_req(path: &Path, label: &str) -> Result<std::fs::Metadata, ApiError> {
    regular_metadata_opt(path, label)?
        .ok_or_else(|| ApiError::coded(ERR_NOT_FOUND, format!("Config profile not found: {label}")))
}

pub(crate) fn load_manifest(config_dir: &Path) -> Result<ProfileManifest, ApiError> {
    if !verify_regular_config_dir(config_dir)? {
        return Ok(ProfileManifest::default());
    }
    let manifest_path = config_dir.join(PROFILES_FILE);
    let Some(meta) = regular_metadata_opt(&manifest_path, PROFILES_FILE)? else {
        return Ok(ProfileManifest::default());
    };
    if meta.len() > 1024 * 1024 {
        return Err(PatchError::Unavailable.into());
    }
    ref_config::load_profiles_manifest(config_dir)
        .map(|opt| opt.unwrap_or_default())
        .map_err(|_| ApiError::from("Invalid profiles manifest."))
}

fn save_manifest(
    guard: &StoreGuard,
    _config_dir: &Path,
    manifest: &ProfileManifest,
) -> Result<(), ApiError> {
    store::write_manifest(guard, manifest)
}

fn modified_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_root_auto_discovered(name: &str) -> bool {
    !is_reserved_name(name) && (is_json_or_jsonc(name) || is_legacy_bak(name))
}

fn discover_root_profiles(dir: &Path) -> Result<Vec<ResolvedProfile>, ApiError> {
    if !verify_regular_config_dir(dir)? {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(dir)
        .map_err(|e| ApiError::from(format!("Cannot read {}: {e}", dir.display())))?;
    let mut out = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !is_root_auto_discovered(name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        out.push(ResolvedProfile {
            display_file: name.to_string(),
            state_key: name.to_string(),
            path,
            is_external: false,
            auto_discovered: true,
        });
    }
    Ok(out)
}

fn active_profile(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
) -> Result<ResolvedProfile, ApiError> {
    let raw = manifest.active.as_deref().unwrap_or(ACTIVE_FILE);
    let requested = resolve_profile(config_dir, home, raw)?;
    let identity = profile_identity(config_dir, &requested.path);
    // This selects a spelling, not an authorization. In particular, different
    // missing names are not proof of distinct files. snapshot/bound checks
    // the directory rules against subscriptions, active and registrations.
    let matches = |target: &ResolvedProfile| -> Result<bool, ApiError> {
        let same = profile_identity(config_dir, &target.path) == identity;
        if !same && (target.path == requested.path || target.state_key == requested.state_key) {
            // The requested file changed while resolving this very spelling.
            return Err(PatchError::Stale.into());
        }
        Ok(same)
    };
    let mut bound = None;
    for spec in &manifest.subscriptions {
        let Ok(target) = resolve_profile(config_dir, home, &spec.file) else {
            continue;
        };
        if !matches(&target)? {
            continue;
        }
        if bound.is_some() {
            return Err(PatchError::Unavailable.into());
        }
        bound = Some(target);
    }
    if let Some(target) = bound {
        return Ok(target);
    }
    // An explicit external registration takes precedence over discovery,
    // including discovery of the default ref.json under its relative name.
    for file in &manifest.files {
        if let Ok(target) = resolve_profile(config_dir, home, file)
            && target.is_external
            && matches(&target)?
        {
            // Two spellings of the same external state key (~/ and absolute)
            // use the registered display name, never an internal delete.
            return Ok(target);
        }
    }
    Ok(requested)
}

fn parse_raw_object(raw: &str) -> (Value, Option<String>) {
    match ref_config::parse_jsonc(raw) {
        Ok(v @ Value::Object(_)) => (v, None),
        Ok(_) => (Value::Null, Some("config must be a JSON object".into())),
        Err(e) => (Value::Null, Some(e.to_string())),
    }
}

fn require_object(raw: &str) -> Result<Map<String, Value>, ApiError> {
    match ref_config::parse_jsonc(raw) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("Config must be a JSON object.".into()),
        Err(e) => Err(format!("Invalid JSONC: {e}").into()),
    }
}

fn extract_label(parsed: &Value) -> Option<String> {
    parsed
        .get(LABEL_KEY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn normalize_opt_name(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn summarize_profile(exists: bool, parsed: &Value, parse_error: Option<&str>) -> String {
    if parse_error.is_some() {
        return "syntax error".into();
    }
    if !exists {
        return "not created yet".into();
    }
    let Some(obj) = parsed.as_object() else {
        return "empty".into();
    };
    let mut parts = Vec::new();
    if let Some(providers) = obj.get("provider").and_then(Value::as_object)
        && !providers.is_empty()
    {
        let n = providers.len();
        let noun = if n == 1 { "provider" } else { "providers" };
        parts.push(format!("{n} {noun}"));
    }
    if let Some(model) = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(model.to_string());
    }
    if let Some(mcp) = obj.get("mcp").and_then(Value::as_object)
        && !mcp.is_empty()
    {
        parts.push(format!("{} mcp", mcp.len()));
    }
    if parts.is_empty()
        && let Some(agents) = obj.get("agent").and_then(Value::as_object)
        && !agents.is_empty()
    {
        let n = agents.len();
        let noun = if n == 1 { "agent" } else { "agents" };
        parts.push(format!("{n} {noun}"));
    }
    if parts.is_empty() {
        "empty".into()
    } else {
        parts.join(" · ")
    }
}

fn collect_env_vars(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::String(s) => collect_env_vars_in_str(s, out),
        Value::Array(items) => {
            for item in items {
                collect_env_vars(item, out);
            }
        }
        Value::Object(map) => {
            for val in map.values() {
                collect_env_vars(val, out);
            }
        }
        _ => {}
    }
}

fn collect_env_vars_in_str(mut rest: &str, out: &mut BTreeSet<String>) {
    while let Some(start) = rest.find(ENV_OPEN) {
        let after_open = &rest[start + ENV_OPEN.len()..];
        let Some(end) = after_open.find('}') else {
            break;
        };
        let var = after_open[..end].trim();
        if !var.is_empty() {
            out.insert(var.to_string());
        }
        rest = &after_open[end + 1..];
    }
}

fn build_env_status(parsed: &Value, is_mock: bool) -> BTreeMap<String, bool> {
    build_env_status_with(parsed, is_mock, |var| std::env::var(var).ok())
}

fn build_env_status_with(
    parsed: &Value,
    is_mock: bool,
    lookup: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, bool> {
    let mut vars = BTreeSet::new();
    collect_env_vars(parsed, &mut vars);
    vars.into_iter()
        .map(|var| {
            let present = !is_mock && lookup(&var).is_some_and(|v| !v.trim().is_empty());
            (var, present)
        })
        .collect()
}

fn env_config_override(is_mock: bool) -> Option<String> {
    if is_mock {
        return None;
    }
    for key in ["REF_CONFIG", "OPENCODE_CONFIG"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn global_dirs_for_overrides(
    config_dir: &Path,
    home: Option<&Path>,
    is_mock: bool,
) -> Vec<PathBuf> {
    let mut dirs = vec![config_dir.to_path_buf()];
    if is_mock {
        return dirs;
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")));
    if let Some(oc_dir) = std::env::var_os("OPENCODE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(oc_dir));
    } else if let Some(b) = &base {
        dirs.push(b.join("opencode"));
    }
    if let Some(b) = &base {
        let ref_dir = b.join("ref");
        if ref_dir != config_dir {
            dirs.push(ref_dir);
        }
    }
    dirs
}

struct DecodedProfile {
    raw_text: String,
    parsed: Value,
    parse_error: Option<String>,
    invalid_utf8: bool,
}

impl DecodedProfile {
    fn empty() -> Self {
        Self {
            raw_text: EMPTY_CONFIG_TEXT.to_string(),
            parsed: json!({}),
            parse_error: None,
            invalid_utf8: false,
        }
    }
}

fn decode_profile_bytes(bytes: &[u8]) -> DecodedProfile {
    match std::str::from_utf8(bytes) {
        Ok(raw) => {
            let (parsed, parse_error) = parse_raw_object(raw);
            DecodedProfile {
                raw_text: raw.to_string(),
                parsed,
                parse_error,
                invalid_utf8: false,
            }
        }
        Err(_) => DecodedProfile {
            raw_text: String::from_utf8_lossy(bytes).into_owned(),
            parsed: Value::Null,
            parse_error: Some(INVALID_UTF8_ERROR.to_string()),
            invalid_utf8: true,
        },
    }
}

fn build_subscription_view(
    spec: &SubscriptionSpec,
    state: Option<&SubscriptionState>,
) -> ConfigSubscription {
    ConfigSubscription {
        name: normalize_opt_name(spec.name.as_deref()),
        url: spec.url.clone(),
        auto_update: spec.auto_update,
        interval_minutes: spec.interval_minutes,
        update_on_startup: spec.update_on_startup.unwrap_or(spec.auto_update),
        last_checked_at: state.and_then(|s| s.last_checked_at),
        last_updated_at: state.and_then(|s| s.last_updated_at),
        last_error: state.and_then(SubscriptionState::safe_error),
    }
}

fn build_entry(
    resolved: &ResolvedProfile,
    active: bool,
    meta: Option<&std::fs::Metadata>,
    decoded: &DecodedProfile,
    subscription: Option<ConfigSubscription>,
) -> ConfigFileEntry {
    let exists = meta.is_some();
    let summary = if decoded.invalid_utf8 {
        INVALID_UTF8_SUMMARY.to_string()
    } else {
        summarize_profile(exists, &decoded.parsed, decoded.parse_error.as_deref())
    };
    let label = subscription
        .as_ref()
        .and_then(|s| normalize_opt_name(s.name.as_deref()))
        .or_else(|| extract_label(&decoded.parsed));
    ConfigFileEntry {
        file: resolved.display_file.clone(),
        active,
        exists,
        label,
        summary,
        modified_at: meta.map_or(0, modified_ms),
        size: meta.map_or(0, std::fs::Metadata::len),
        is_external: resolved.is_external,
        subscription,
    }
}

fn require_config_dir(hub: &Hub) -> Result<PathBuf, ApiError> {
    hub.opts
        .config_dir
        .clone()
        .ok_or_else(|| ApiError::from("Global config directory is not configured."))
}

fn normalized_dedup_key(config_dir: &Path, path: &Path) -> PathBuf {
    if store::check_path(path).is_err() {
        // Never canonicalize through a broken link. The entry can still be
        // identified lexically for a warning or removal from files[].
        return path.to_path_buf();
    }
    let mut parent = path;
    let mut missing = Vec::new();
    loop {
        match dunce::canonicalize(parent) {
            Ok(mut real) => {
                real.extend(missing.into_iter().rev());
                if let Ok(root) = dunce::canonicalize(config_dir)
                    && let Ok(relative) = real.strip_prefix(root)
                {
                    return config_dir.join(relative);
                }
                return real;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (Some(name), Some(next)) = (parent.file_name(), parent.parent()) else {
                    return path.to_path_buf();
                };
                missing.push(name);
                parent = next;
            }
            Err(_) => return path.to_path_buf(),
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum ProfileIdentity {
    #[cfg(unix)]
    File(u64, u64),
    Path(PathBuf),
}

fn profile_identity(dir: &Path, path: &Path) -> ProfileIdentity {
    #[cfg(unix)]
    if store::check_path(path).is_ok()
        && let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.is_file()
    {
        use std::os::unix::fs::MetadataExt;
        return ProfileIdentity::File(meta.dev(), meta.ino());
    }
    ProfileIdentity::Path(normalized_dedup_key(dir, path))
}

fn check_registration(dir: &Path, home: Option<&Path>, snap: &Snapshot) -> Result<(), ApiError> {
    let identity = profile_identity(dir, &snap.target.path);
    let mut registered = None;
    let registrations = snap
        .manifest
        .files
        .iter()
        .chain(&snap.manifest.active)
        .chain(snap.manifest.subscriptions.iter().map(|s| &s.file));
    for raw in registrations {
        let Ok(entry) = resolve_profile(dir, home, raw) else {
            continue;
        };
        let other = profile_identity(dir, &entry.path);
        // Differently spelled missing targets have already passed the
        // store's directory-aware checks. Never fold arbitrary path strings.
        if other != identity {
            continue;
        }
        // When old references disagree, only the external entry can safely
        // represent the target. Its deletion must remain an unregistration.
        if registered.is_none() || entry.is_external {
            registered = Some(entry.display_file);
        }
        if entry.is_external {
            break;
        }
    }
    if registered.is_some_and(|file| file != snap.file) {
        return Err("Use the existing profile entry instead of an alias.".into());
    }
    Ok(())
}

struct CollectedProfiles {
    active: ResolvedProfile,
    discovered: BTreeMap<String, ResolvedProfile>,
    warnings: Vec<String>,
}

fn collect_manifest_profiles(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
) -> Result<CollectedProfiles, ApiError> {
    let active = active_profile(config_dir, home, manifest)?;
    let mut map: BTreeMap<String, ResolvedProfile> = BTreeMap::new();
    let mut seen_paths = BTreeSet::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut insert_profile = |prof: ResolvedProfile| {
        if map.contains_key(&prof.state_key) {
            return;
        }
        if !seen_paths.insert(profile_identity(config_dir, &prof.path)) {
            return;
        }
        map.insert(prof.state_key.clone(), prof);
    };

    // Prefer the bound spelling over an auto-discovered alias. The snapshot
    // still verifies the actual target independently on every operation.
    for spec in &manifest.subscriptions {
        match resolve_profile(config_dir, home, &spec.file) {
            Ok(res) => insert_profile(res),
            Err(_) => warnings.push("Invalid subscription entry in profiles.json.".into()),
        }
    }
    insert_profile(active.clone());
    for raw in &manifest.files {
        match resolve_profile(config_dir, home, raw) {
            Ok(res) => insert_profile(res),
            Err(err) => {
                if raw.contains("://") {
                    warnings.push("Invalid profile path in profiles.json.".into());
                } else {
                    warnings.push(format!(
                        "Invalid profile entry {raw:?} in {PROFILES_FILE}: {err}"
                    ));
                }
            }
        }
    }
    for item in discover_root_profiles(config_dir)? {
        insert_profile(item);
    }
    Ok(CollectedProfiles {
        active,
        discovered: map,
        warnings,
    })
}

fn ensure_registered_if_needed(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &mut ProfileManifest,
    resolved: &ResolvedProfile,
) -> bool {
    let before = manifest.files.len();
    let identity = profile_identity(config_dir, &resolved.path);
    let registered = |file: &str| {
        resolve_profile(config_dir, home, file)
            .is_ok_and(|r| profile_identity(config_dir, &r.path) == identity)
    };
    let bound = manifest.subscriptions.iter().any(|s| registered(&s.file));
    let mut kept = false;
    let mut changed = false;
    manifest.files.retain_mut(|file| {
        if !registered(file) {
            return true;
        }
        if bound || kept {
            return false;
        }
        kept = true;
        if resolved.is_external && !is_external_raw(file.trim()) {
            file.clone_from(&resolved.display_file);
            changed = true;
        }
        true
    });
    if resolved.auto_discovered || bound || kept {
        return changed || before != manifest.files.len();
    }
    manifest.files.push(resolved.display_file.clone());
    true
}

fn remove_from_files(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &mut ProfileManifest,
    state_key: &str,
) -> bool {
    let Ok(target) = resolve_profile(config_dir, home, state_key) else {
        return false;
    };
    let identity = profile_identity(config_dir, &target.path);
    let before = manifest.files.len();
    manifest.files.retain(|f| {
        resolve_profile(config_dir, home, f)
            .ok()
            .is_none_or(|r| profile_identity(config_dir, &r.path) != identity)
    });
    manifest.files.len() != before
}

fn remove_from_subscriptions(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &mut ProfileManifest,
    state_key: &str,
) -> bool {
    let before = manifest.subscriptions.len();
    manifest
        .subscriptions
        .retain(|s| !spec_matches_key(config_dir, home, s, state_key));
    manifest.subscriptions.len() != before
}

fn slugify_profile_name(raw: &str) -> Option<String> {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= MAX_SLUG_LEN {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    (!slug.is_empty()).then_some(slug)
}

fn generate_unique_profile(
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    stem: Option<String>,
) -> Result<ResolvedProfile, ApiError> {
    let taken: BTreeSet<String> = manifest
        .files
        .iter()
        .filter_map(|f| {
            resolve_profile(config_dir, home, f)
                .ok()
                .map(|r| r.state_key)
        })
        .chain(manifest.subscriptions.iter().filter_map(|s| {
            resolve_profile(config_dir, home, &s.file)
                .ok()
                .map(|r| r.state_key)
        }))
        .collect();

    let is_available = |name: &str| -> bool {
        if is_reserved_name(name) || taken.contains(name) {
            return false;
        }
        std::fs::symlink_metadata(config_dir.join(name)).is_err()
    };
    if let Some(base) = stem {
        let first = format!("{base}.json");
        if is_available(&first) {
            return resolve_profile(config_dir, home, &first);
        }
        for n in 2..=MAX_GENERATED_PROFILE_ATTEMPTS {
            let cand = format!("{base}-{n}.json");
            if is_available(&cand) {
                return resolve_profile(config_dir, home, &cand);
            }
        }
    } else {
        for n in 1..=MAX_GENERATED_PROFILE_ATTEMPTS {
            let cand = format!("profile-{n}.json");
            if is_available(&cand) {
                return resolve_profile(config_dir, home, &cand);
            }
        }
    }
    Err("Could not allocate a unique config profile filename.".into())
}

async fn load_proxy_for_cwd(
    hub: &Arc<Hub>,
    cwd: &str,
) -> Result<ref_config::ProxyConfig, ApiError> {
    crate::ops::load_config_checked(hub, PathBuf::from(cwd))
        .await
        .map(|cfg| cfg.proxy)
}

impl From<PatchError> for ApiError {
    fn from(error: PatchError) -> Self {
        match error {
            PatchError::Invalid => "Invalid subscription JSONC object.".into(),
            PatchError::Limit => "Subscription edit limit exceeded.".into(),
            PatchError::Stale => {
                Self::coded(ERR_CONFIG_STALE, "Configuration changed. Read it again.")
            }
            PatchError::Unavailable => Self::coded(
                ERR_CONFIG_UNAVAILABLE,
                "Subscription state unavailable. Review the file before continuing.",
            ),
            PatchError::InvalidReset => Self::coded(ERR_INVALID_RESET, "Invalid reset target."),
            PatchError::Conflict(_) => Self::coded(
                ERR_CONFIG_CONFLICT,
                "Subscription changes conflict with local edits.",
            ),
            PatchError::TrustRequired => Self::coded(
                ERR_CONFIG_TRUST_REQUIRED,
                "Subscription destination requires review.",
            ),
        }
    }
}

fn unknown() -> ApiError {
    ApiError::coded(
        ERR_CONFIG_COMMIT_UNKNOWN,
        "Configuration write outcome unknown. Read it again before retrying.",
    )
}

#[derive(Clone, Copy)]
pub(crate) enum Access {
    Read,
    Write,
    Preview,
}

/// The inter-process guard lives in the blocking job, not the waiting future.
/// Even cancellation cannot let another cooperating writer see half a commit.
pub(crate) async fn with_store<T: Send + 'static>(
    hub: &Arc<Hub>,
    access: Access,
    op: impl FnOnce(&Arc<Hub>, &Path, &StoreGuard) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let dir = require_config_dir(hub)?;
    let _lock = hub.config_files_lock.lock().await;
    let hub = hub.clone();
    tokio::task::spawn_blocking(move || {
        verify_regular_config_dir(&dir)?;
        let guard = match access {
            Access::Read => store::lock_read(&dir)?,
            Access::Write => store::lock(&dir, true)?,
            Access::Preview => store::lock(&dir, false)?,
        };
        if !matches!(access, Access::Preview) {
            store::recover(&guard, effective_home(&hub))?;
        }
        let result = op(&hub, &dir, &guard)?;
        if matches!(access, Access::Read) {
            guard.finish_read()?;
        }
        Ok(result)
    })
    .await
    .map_err(|_| match access {
        Access::Write => unknown(),
        _ => ApiError::from(PatchError::Unavailable),
    })?
}

fn verify_revision(snap: &Snapshot, expected: Option<&str>) -> Result<(), ApiError> {
    let actual = snap.spec.as_ref().map(|_| snap.revision.as_str());
    if actual != expected || actual == Some("") {
        return Err(PatchError::Stale.into());
    }
    Ok(())
}

pub(crate) fn require_editable(snap: &Snapshot) -> Result<(), ApiError> {
    match snap.status {
        Some(EditStatus::Ready | EditStatus::Conflict | EditStatus::TrustRequired)
            if snap.spec.is_some() && snap.record().is_some() =>
        {
            Ok(())
        }
        _ => Err(PatchError::Unavailable.into()),
    }
}

fn subscription_edits(snap: &Snapshot) -> Result<Option<SubscriptionEdits>, ApiError> {
    if snap.spec.is_none() {
        return Ok(None);
    }
    let status = snap.status.ok_or(PatchError::Unavailable)?;
    let changes = if require_editable(snap).is_ok() {
        let record = snap.record().ok_or(PatchError::Unavailable)?;
        let latest = record.candidate.as_ref().map_or(&record.base, |c| &c.raw);
        patch::changes(&patch::parse(latest)?, &record.patch, &record.blocked)
    } else {
        Vec::new()
    };
    Ok(Some(SubscriptionEdits {
        revision: snap.revision.clone(),
        status,
        changes,
    }))
}

// snapshot registers the identity, byte stamp and modification time under
// the parent guard. finish_read rechecks that generation before we return
// any row, including a missing one. Never open the file again for decoding.
fn listed_metadata(snap: &Snapshot) -> Result<Option<std::fs::Metadata>, ApiError> {
    let meta = regular_metadata_opt(&snap.target.path, "profile")?;
    if meta.as_ref().map(std::fs::Metadata::len)
        != snap.effective.as_ref().map(|bytes| bytes.len() as u64)
    {
        return Err(PatchError::Stale.into());
    }
    Ok(meta)
}

/// The caller holds the same guard for both mutation and response construction.
fn build_info(
    hub: &Arc<Hub>,
    config_dir: &Path,
    guard: &StoreGuard,
    selected_raw: Option<&str>,
    cwd: &str,
) -> Result<Value, ApiError> {
    let is_mock = hub.opts.sandbox_cwd.is_some();
    let home = effective_home(hub);
    let manifest = load_manifest(config_dir)?;
    let CollectedProfiles {
        active,
        discovered,
        warnings: mut extra_warnings,
    } = collect_manifest_profiles(config_dir, home, &manifest)?;

    let raw = selected_raw.map(str::trim).filter(|s| !s.is_empty());
    let snap = store::snapshot(guard, home, raw.unwrap_or(&active.display_file))?;
    if snap.manifest != manifest {
        return Err(PatchError::Stale.into());
    }
    let selected = &snap.target;
    let subscription_edits = subscription_edits(&snap)?;
    let meta = listed_metadata(&snap)?;
    let mut damaged = snap.status == Some(EditStatus::Damaged);
    let selected_dedup_key = profile_identity(config_dir, &selected.path);
    if !discovered.contains_key(&selected.state_key) && snap.effective.is_none() {
        return Err(ApiError::coded(ERR_NOT_FOUND, "Config profile not found."));
    }
    let selected_decoded = snap
        .effective
        .as_deref()
        .map_or_else(DecodedProfile::empty, decode_profile_bytes);
    let override_key = manifest
        .active
        .is_none()
        .then(|| profile_identity(config_dir, &config_dir.join(JSONC_OVERRIDE_FILE)));
    let mut has_jsonc_override =
        meta.is_some() && override_key.as_ref() == Some(&selected_dedup_key);
    let mut files = Vec::with_capacity(discovered.len());
    for (key, prof) in &discovered {
        let is_selected = key == &selected.state_key
            || profile_identity(config_dir, &prof.path) == selected_dedup_key;
        if is_selected {
            continue;
        }
        let row = match store::snapshot(guard, home, &prof.display_file) {
            Ok(row) => row,
            Err(err) if err.code.is_none() || err.code == Some(ERR_CONFIG_UNAVAILABLE) => {
                // Keep the old registration diagnostic for a broken entry.
                // Lock contention must not disclose the path or lock details.
                if !prof.is_external
                    && store::check_path(&prof.path).is_err()
                    && manifest.files.contains(&prof.display_file)
                {
                    extra_warnings.push(format!("Unsafe config profile: {}", prof.display_file));
                } else {
                    extra_warnings.push("Config profile unavailable.".into());
                }
                continue;
            }
            Err(err) => return Err(err),
        };
        if row.manifest != manifest {
            return Err(PatchError::Stale.into());
        }
        if row.target != *prof {
            // Discovery does not normalize OS filenames. A filename that
            // resolves to another profile must not borrow that profile's row.
            extra_warnings.push("Config profile unavailable.".into());
            continue;
        }
        let row_meta = listed_metadata(&row)?;
        damaged |= row.status == Some(EditStatus::Damaged);
        let decoded = row
            .effective
            .as_deref()
            .map_or_else(DecodedProfile::empty, decode_profile_bytes);
        if row_meta.is_some()
            && override_key.as_ref() == Some(&profile_identity(config_dir, &prof.path))
        {
            has_jsonc_override = true;
        }
        files.push(build_entry(
            prof,
            key == &active.state_key,
            row_meta.as_ref(),
            &decoded,
            row.spec
                .as_ref()
                .map(|spec| build_subscription_view(spec, row.state.as_ref())),
        ));
    }
    if damaged {
        extra_warnings.push("Subscription state unavailable.".into());
    }
    let selected_active = active.state_key == selected.state_key
        || profile_identity(config_dir, &active.path) == selected_dedup_key;
    files.push(build_entry(
        selected,
        selected_active,
        meta.as_ref(),
        &selected_decoded,
        snap.spec
            .as_ref()
            .map(|spec| build_subscription_view(spec, snap.state.as_ref())),
    ));
    files.sort_by(|a, b| {
        (!a.active, a.file != ACTIVE_FILE, a.file.as_str()).cmp(&(
            !b.active,
            b.file != ACTIVE_FILE,
            b.file.as_str(),
        ))
    });

    let selected_content = selected_decoded;
    let env_status = build_env_status(&selected_content.parsed, is_mock);
    let env_override = env_config_override(is_mock);
    let globals = global_dirs_for_overrides(config_dir, home, is_mock);
    let project_overrides = ref_config::project_config_files(
        home,
        &globals,
        hub.opts.sandbox_cwd.as_deref(),
        Path::new(cwd),
    )
    .into_iter()
    .map(|p| p.to_string_lossy().into_owned())
    .collect();

    // Even a root without subscriptions may reference another root's E.
    // Do not reopen or expand unverified layers just to populate warnings.
    let mut warnings = vec!["Merged configuration warnings unavailable.".into()];
    guard.finish_read()?;
    warnings.extend(extra_warnings);
    let info = ConfigFilesInfo {
        config_dir: config_dir.to_string_lossy().into_owned(),
        files,
        selected_file: selected.display_file.clone(),
        raw_text: selected_content.raw_text,
        parsed: selected_content.parsed,
        parse_error: selected_content.parse_error,
        env_status,
        has_jsonc_override,
        env_config_override: env_override,
        project_overrides,
        warnings,
        subscription_edits,
    };
    serde_json::to_value(info).map_err(|_| PatchError::Unavailable.into())
}

fn after_write(
    hub: &Arc<Hub>,
    dir: &Path,
    guard: &StoreGuard,
    selected: Option<&str>,
    cwd: &str,
) -> Result<Value, ApiError> {
    build_info(hub, dir, guard, selected, cwd).map_err(|_| unknown())
}

pub(crate) async fn get_config_files(
    hub: &Arc<Hub>,
    file: Option<String>,
    cwd: String,
) -> Result<Value, ApiError> {
    with_store(hub, Access::Read, move |hub, dir, guard| {
        build_info(hub, dir, guard, file.as_deref(), &cwd)
    })
    .await
}

pub(crate) async fn preview_config_reset(
    hub: &Arc<Hub>,
    file: String,
    expected_revision: String,
    content: String,
    release_ids: Vec<String>,
    target: ResetTarget,
) -> Result<Value, ApiError> {
    with_store(hub, Access::Preview, move |hub, _, guard| {
        let snap = store::snapshot(guard, effective_home(hub), &file)?;
        verify_revision(&snap, Some(&expected_revision))?;
        require_editable(&snap)?;
        let draft = patch::parse(&content)?;
        let preview = patch::preview(&snap, &draft, &release_ids, &target)?;
        serde_json::to_value(preview).map_err(|_| PatchError::Unavailable.into())
    })
    .await
}

fn write_local(
    guard: &StoreGuard,
    dir: &Path,
    home: Option<&Path>,
    snap: &Snapshot,
    content: String,
) -> Result<(), ApiError> {
    if snap.spec.is_some() {
        return Err(PatchError::Stale.into());
    }
    check_registration(dir, home, snap)?;
    let mut manifest = snap.manifest.clone();
    let register = ensure_registered_if_needed(dir, home, &mut manifest, &snap.target);
    write_local_cow(&snap.target.path, content.as_bytes(), || {
        let current = store::snapshot(guard, home, &snap.file)?;
        if !snap.same_target(&current) || current.manifest != snap.manifest {
            return Err(PatchError::Stale.into());
        }
        check_registration(dir, home, &current)?;
        guard.finish_read()
    })?;
    let published = store::snapshot(guard, home, &snap.file).map_err(|_| unknown())?;
    if published.target != snap.target
        || published.spec.is_some()
        || published.manifest != snap.manifest
        || published.effective.as_deref() != Some(content.as_bytes())
    {
        return Err(unknown());
    }
    if register {
        save_manifest(guard, dir, &manifest).map_err(|_| unknown())?;
    }
    Ok(())
}

pub(crate) async fn save_config_file(
    hub: &Arc<Hub>,
    file: String,
    content: String,
    cwd: String,
    expected_revision: Option<String>,
    release_ids: Vec<String>,
) -> Result<Value, ApiError> {
    with_store(hub, Access::Write, move |hub, dir, guard| {
        let home = effective_home(hub);
        let snap = store::snapshot(guard, home, &file)?;
        verify_revision(&snap, expected_revision.as_deref())?;
        if snap.spec.is_none() {
            if !release_ids.is_empty() {
                return Err(PatchError::Stale.into());
            }
            require_object(&content)?;
            write_local(guard, dir, home, &snap, content)?;
        } else {
            require_editable(&snap)?;
            let draft = patch::parse(&content)?;
            let (ops, effective) = patch::propose(&snap, &draft, &release_ids)?;
            let prior = snap.record().ok_or(PatchError::Unavailable)?;
            if prior.patch == ops && prior.candidate.is_none() && release_ids.is_empty() {
                let mut info = build_info(hub, dir, guard, Some(&snap.file), &cwd)?;
                if let Some(warnings) = info["warnings"].as_array_mut() {
                    warnings.push(json!("Only structural subscription edits are saved."));
                }
                return Ok(info);
            }
            let mut state = snap.state.clone().ok_or(PatchError::Unavailable)?;
            if let Some(candidate) = prior.candidate.clone() {
                state.accept(candidate)?;
            }
            let record = state.record.as_mut().ok_or(PatchError::Unavailable)?;
            record.patch = ops;
            record.effective_sha256 = store::sha256(effective.raw.as_bytes());
            record.renew();
            store::commit(
                guard,
                &snap,
                CommitPlan {
                    manifest: snap.manifest.clone(),
                    state: Some(state),
                    effective: Some(effective.raw.into_bytes()),
                },
            )?;
        }
        after_write(hub, dir, guard, Some(&snap.file), &cwd)
    })
    .await
}

pub(crate) async fn create_config_file(
    hub: &Arc<Hub>,
    label: Option<String>,
    clone_current: bool,
    content: Option<String>,
    file: Option<String>,
    subscription: Option<ConfigSubscriptionInput>,
    cwd: String,
) -> Result<Value, ApiError> {
    let config_dir = require_config_dir(hub)?;
    if let Some(sub_in) = subscription {
        return create_subscribed_config_file(hub, config_dir, label, file, sub_in, cwd).await;
    }

    with_store(hub, Access::Write, move |hub, dir, guard| {
        let home = effective_home(hub);
        let manifest = load_manifest(dir)?;
        let label_trimmed = normalize_opt_name(label.as_deref());
        let target = if let Some(raw) = file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            resolve_profile(dir, home, raw)?
        } else if manifest.active.is_none()
            && label_trimmed.is_none()
            && regular_metadata_opt(&dir.join(ACTIVE_FILE), ACTIVE_FILE)?.is_none()
        {
            resolve_profile(dir, home, ACTIVE_FILE)?
        } else {
            let stem = label_trimmed.as_deref().and_then(slugify_profile_name);
            generate_unique_profile(dir, home, &manifest, stem)?
        };
        let snap = store::snapshot(guard, home, &target.display_file)?;
        if snap.spec.is_some() || snap.effective.is_some() {
            return Err("Config profile already exists.".into());
        }
        let mut map = if let Some(raw) = content {
            require_object(&raw)?
        } else if clone_current {
            let active = active_profile(dir, home, &manifest)?;
            let source = store::snapshot(guard, home, &active.display_file)?;
            if source.manifest != manifest || snap.manifest != manifest {
                return Err(PatchError::Stale.into());
            }
            if source.status == Some(EditStatus::BaselineMissing) {
                // As in the runtime loader, accept only an exact legacy baseline.
                store::migrate(&source)?;
            } else if source.spec.is_some() {
                require_editable(&source)?;
            }
            match source.effective {
                Some(bytes) => {
                    let raw = std::str::from_utf8(&bytes).map_err(|_| INVALID_UTF8_ERROR)?;
                    require_object(raw)?
                }
                None => Map::new(),
            }
        } else {
            Map::new()
        };

        if let Some(lbl) = label {
            let trimmed = lbl.trim();
            if trimmed.is_empty() {
                map.remove(LABEL_KEY);
            } else {
                map.insert(LABEL_KEY.to_string(), Value::String(trimmed.to_string()));
            }
        }

        let mut new_text =
            serde_json::to_string_pretty(&Value::Object(map)).expect("object serializes");
        new_text.push('\n');

        write_local(guard, dir, home, &snap, new_text)?;
        after_write(hub, dir, guard, Some(&snap.file), &cwd)
    })
    .await
}

fn subscription_spec(
    file: String,
    input: ConfigSubscriptionInput,
) -> Result<SubscriptionSpec, ApiError> {
    validate_interval_minutes(input.interval_minutes)?;
    Ok(SubscriptionSpec {
        name: normalize_opt_name(input.name.as_deref()),
        file,
        url: validate_subscription_url(&input.url)?,
        auto_update: input.auto_update,
        interval_minutes: input.interval_minutes,
        update_on_startup: input.update_on_startup,
    })
}

async fn create_subscribed_config_file(
    hub: &Arc<Hub>,
    config_dir: PathBuf,
    label: Option<String>,
    file: Option<String>,
    sub_in: ConfigSubscriptionInput,
    cwd: String,
) -> Result<Value, ApiError> {
    let (snap, spec) = with_store(hub, Access::Write, move |hub, _, guard| {
        let home = effective_home(hub);
        let name = match file.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => raw.to_owned(),
            None => {
                // A path component of the URL can be a bearer secret.
                let stem = sub_in
                    .name
                    .as_deref()
                    .and_then(slugify_profile_name)
                    .or_else(|| label.as_deref().and_then(slugify_profile_name))
                    .unwrap_or_else(|| "subscription".into());
                let manifest = load_manifest(&config_dir)?;
                generate_unique_profile(&config_dir, home, &manifest, Some(stem))?.display_file
            }
        };
        let snap = store::snapshot(guard, home, &name)?;
        if snap.effective.is_some() || snap.spec.is_some() {
            return Err("Config profile already exists.".into());
        }
        check_registration(&config_dir, home, &snap)?;
        let spec = subscription_spec(snap.file.clone(), sub_in)?;
        Ok((snap, spec))
    })
    .await?;
    fetch_binding(hub, snap, spec, cwd).await
}

/// Both first bind and an explicit source change start a completely new binding.
/// Do not alter the old file or validators until the new document is accepted.
async fn fetch_binding(
    hub: &Arc<Hub>,
    expected: Snapshot,
    spec: SubscriptionSpec,
    cwd: String,
) -> Result<Value, ApiError> {
    let proxy = load_proxy_for_cwd(hub, &cwd).await?;
    let fetched = subscriptions::fetch_subscription(&spec.url, &proxy, None, None).await;
    with_store(hub, Access::Write, move |hub, dir, guard| {
        let home = effective_home(hub);
        let snap = store::snapshot(guard, home, &expected.file)?;
        // Removing an external registration changes neither the file nor its
        // identity. Only initial bindings depend on the registration snapshot.
        if !expected.same_target(&snap)
            || (expected.spec.is_none() && expected.manifest != snap.manifest)
        {
            return Err(PatchError::Stale.into());
        }
        if expected.spec.is_none() {
            check_registration(dir, home, &snap)?;
        }
        let FetchOutcome::Updated(download) = fetched? else {
            return Err("Unexpected HTTP 304.".into());
        };
        let mut manifest = snap.manifest.clone();
        remove_from_files(dir, home, &mut manifest, &snap.target.state_key);
        remove_from_subscriptions(dir, home, &mut manifest, &snap.target.state_key);
        let effective = Some(download.raw.as_bytes().to_vec());
        let state = Some(SubscriptionState::initial(&spec.url, download));
        manifest.subscriptions.push(spec);
        store::commit(
            guard,
            &snap,
            CommitPlan {
                manifest,
                state,
                effective,
            },
        )?;
        after_write(hub, dir, guard, Some(&snap.file), &cwd)
    })
    .await
}

pub(crate) async fn select_config_file(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
) -> Result<Value, ApiError> {
    with_store(hub, Access::Write, move |hub, dir, guard| {
        let home = effective_home(hub);
        let snap = store::snapshot(guard, home, &file)?;
        let target = &snap.target;
        if snap.spec.is_some() {
            require_editable(&snap)?;
        } else {
            check_registration(dir, home, &snap)?;
        }
        regular_metadata_req(&target.path, &target.display_file)?;
        let bytes = snap.effective.as_deref().ok_or(PatchError::Stale)?;
        require_object(std::str::from_utf8(bytes).map_err(|_| INVALID_UTF8_ERROR)?)?;
        let mut manifest = snap.manifest.clone();
        let active = active_profile(dir, home, &manifest)?;
        if profile_identity(dir, &active.path) != profile_identity(dir, &target.path) {
            manifest.active =
                (target.state_key != ACTIVE_FILE).then(|| target.display_file.clone());
        }
        if manifest.active.is_none() && !override_ready(guard, dir, home, &manifest)? {
            return Err(PatchError::Unavailable.into());
        }
        ensure_registered_if_needed(dir, home, &mut manifest, target);
        if manifest == snap.manifest {
            return build_info(hub, dir, guard, Some(&snap.file), &cwd);
        }
        save_manifest(guard, dir, &manifest)?;
        after_write(hub, dir, guard, Some(&snap.file), &cwd)
    })
    .await
}

enum Binding {
    Done(Value),
    Fetch(Box<Snapshot>, SubscriptionSpec),
}

pub(crate) async fn set_config_subscription(
    hub: &Arc<Hub>,
    file: String,
    subscription: Option<ConfigSubscriptionInput>,
    cwd: String,
    expected_revision: Option<String>,
) -> Result<Value, ApiError> {
    let work = cwd.clone();
    let action = with_store(hub, Access::Write, move |hub, dir, guard| {
        let home = effective_home(hub);
        let snap = store::snapshot(guard, home, &file)?;
        verify_revision(&snap, expected_revision.as_deref())?;
        let mut manifest = snap.manifest.clone();
        let key = &snap.target.state_key;
        let state = if let Some(input) = subscription {
            let spelling = snap.spec.as_ref().map_or(&snap.file, |old| &old.file);
            let spec = subscription_spec(spelling.clone(), input)?;
            let Some(old) = &snap.spec else {
                check_registration(dir, home, &snap)?;
                return Ok(Binding::Fetch(Box::new(snap), spec));
            };
            require_editable(&snap)?;
            if old.url.trim() != spec.url {
                let record = snap.record().ok_or(PatchError::Unavailable)?;
                if !record.patch.0.is_empty() || record.candidate.is_some() {
                    return Err(ApiError::coded(
                        ERR_CONFIG_CONFLICT,
                        "Create a separate subscription or explicitly unlink this one first.",
                    ));
                }
                return Ok(Binding::Fetch(Box::new(snap), spec));
            }
            if *old == spec {
                return build_info(hub, dir, guard, Some(&snap.file), &work).map(Binding::Done);
            }
            let entry = manifest
                .subscriptions
                .iter_mut()
                .find(|entry| *entry == old)
                .ok_or(PatchError::Stale)?;
            *entry = spec;
            let mut state = snap.state.clone().ok_or(PatchError::Unavailable)?;
            state
                .record
                .as_mut()
                .ok_or(PatchError::Unavailable)?
                .renew();
            Some(state)
        } else {
            if !remove_from_subscriptions(dir, home, &mut manifest, key) {
                return Err(ApiError::coded(ERR_NOT_FOUND, "Profile is not subscribed."));
            }
            ensure_registered_if_needed(dir, home, &mut manifest, &snap.target);
            None
        };
        store::commit(
            guard,
            &snap,
            CommitPlan {
                manifest,
                state,
                effective: snap.effective.clone(),
            },
        )?;
        let selected = (snap.effective.is_some() || !snap.target.auto_discovered)
            .then_some(snap.file.as_str());
        after_write(hub, dir, guard, selected, &work).map(Binding::Done)
    })
    .await?;
    match action {
        Binding::Done(info) => Ok(info),
        Binding::Fetch(expected, spec) => fetch_binding(hub, *expected, spec, cwd).await,
    }
}

pub(crate) async fn refresh_config_subscription(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
) -> Result<Value, ApiError> {
    let spec = with_store(hub, Access::Read, move |hub, _, guard| {
        store::snapshot(guard, effective_home(hub), &file)?
            .spec
            .ok_or_else(|| ApiError::coded(ERR_NOT_FOUND, "Profile is not subscribed."))
    })
    .await?;
    let proxy = load_proxy_for_cwd(hub, &cwd).await?;
    let selected = spec.file.clone();
    subscriptions::refresh_with(hub, &spec, &proxy, move |hub, dir, guard, _| {
        after_write(hub, dir, guard, Some(&selected), &cwd)
    })
    .await
}

fn override_ready(
    guard: &StoreGuard,
    dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
) -> Result<bool, ApiError> {
    let mut layer = manifest.clone();
    layer.active = Some(JSONC_OVERRIDE_FILE.into());
    let target = active_profile(dir, home, &layer)?;
    if store::check_path(&target.path).is_err() {
        return Ok(false);
    }
    let snap = store::snapshot(guard, home, &target.display_file)?;
    if snap.target != target
        || profile_identity(dir, &target.path)
            != profile_identity(dir, &dir.join(JSONC_OVERRIDE_FILE))
    {
        return Err(PatchError::Stale.into());
    }
    Ok(snap.spec.is_none() || require_editable(&snap).is_ok())
}

fn pick_next_active(
    guard: &StoreGuard,
    config_dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    deleted_key: &str,
) -> Result<Option<String>, ApiError> {
    let discovered = collect_manifest_profiles(config_dir, home, manifest)?.discovered;
    let deleted = resolve_profile(config_dir, home, deleted_key)?;
    let removed = profile_identity(config_dir, &deleted.path);
    let default_path = config_dir.join(ACTIVE_FILE);
    let default = profile_identity(config_dir, &default_path);
    let override_path = config_dir.join(JSONC_OVERRIDE_FILE);
    // Do not block an explicit successor on an unrelated busy default
    // layer. None, however, consumes both layers (including absent slots).
    let override_ok = || -> Result<bool, ApiError> {
        if removed == profile_identity(config_dir, &override_path) {
            return Ok(!deleted.is_external);
        }
        override_ready(guard, config_dir, home, manifest)
    };
    let mut candidates = Vec::new();
    for prof in discovered.into_values() {
        let id = profile_identity(config_dir, &prof.path);
        if id == removed || store::check_path(&prof.path).is_err() {
            continue;
        }
        let Ok(Some(meta)) = regular_metadata_opt(&prof.path, &prof.display_file) else {
            continue;
        };
        candidates.push((
            id != default,
            std::cmp::Reverse(modified_ms(&meta)),
            prof.display_file,
        ));
    }
    candidates.sort();
    for (non_default, _, file) in candidates {
        // Only a bad candidate is skippable. A failed snapshot may mean we
        // lost the lock or a transaction is unresolved.
        let snap = store::snapshot(guard, home, &file)?;
        let id = profile_identity(config_dir, &snap.target.path);
        let now_non_default = id != profile_identity(config_dir, &default_path);
        if id == removed || now_non_default != non_default || snap.file != file {
            return Err(PatchError::Stale.into());
        }
        if snap.spec.is_some() && require_editable(&snap).is_err() {
            continue;
        }
        let bytes = snap.effective.as_deref().ok_or(PatchError::Stale)?;
        if std::str::from_utf8(bytes).is_ok_and(|raw| require_object(raw).is_ok()) {
            return Ok((non_default || !override_ok()?).then_some(file));
        }
    }

    // None implicitly loads both default layers. Never fall through to an
    // invalid binding, or re-select an external file via its local alias.
    let empty_default = if default == removed {
        !deleted.is_external
    } else {
        let mut fallback = manifest.clone();
        fallback.active = None;
        let target = active_profile(config_dir, home, &fallback)?;
        let snap = store::snapshot(guard, home, &target.display_file)?;
        snap.spec.is_none() && snap.effective.is_none()
    };
    if !empty_default || !override_ok()? {
        return Err(PatchError::Unavailable.into());
    }
    Ok(None)
}

// A missing case alias is deliberately rejected by snapshot (it must not
// claim a default slot on create). Prove the alias while both names exist;
// this changes only the verification spelling, never the removal target.
fn removal_probe(snap: &Snapshot, id: (u64, u64)) -> Result<&str, ApiError> {
    let original = snap.file.as_str();
    if snap.manifest.active.is_some() || !snap.target.auto_discovered {
        return Ok(original);
    }
    let Some(name) = [ACTIVE_FILE, JSONC_OVERRIDE_FILE]
        .into_iter()
        .find(|&name| original != name && original.eq_ignore_ascii_case(name))
    else {
        return Ok(original);
    };
    let slot = snap.target.path.with_file_name(name);
    store::check_path(&slot)?;
    if regular_metadata_opt(&slot, name)?.is_none() {
        return Ok(original);
    }
    let file = local_file(&slot, false)?;
    let slot_id = local_id(&file, false)?;
    if local_id(&local_file(&snap.target.path, false)?, false)? != id {
        return Err(PatchError::Stale.into());
    }
    if slot_id != id {
        return Ok(original);
    }
    if id.1 == 0 || (cfg!(windows) && id.0 == 0) {
        return Err(PatchError::Unavailable.into());
    }
    Ok(name)
}

fn remove_local(guard: &StoreGuard, home: Option<&Path>, snap: &Snapshot) -> Result<(), ApiError> {
    let current = store::snapshot(guard, home, &snap.file)?;
    if snap.target.is_external
        || snap.spec.is_some()
        || snap.effective.is_none()
        || !snap.same_target(&current)
        || current.manifest != snap.manifest
    {
        return Err(PatchError::Stale.into());
    }
    let id = writable_local(&snap.target.path)?.ok_or(PatchError::Stale)?;
    let probe = removal_probe(snap, id)?;
    if probe != snap.file {
        let slot = store::snapshot(guard, home, probe)?;
        if slot.manifest != snap.manifest
            || slot.spec.is_some()
            || slot.target.path != snap.target.path.with_file_name(probe)
            || slot.effective != snap.effective
        {
            return Err(PatchError::Stale.into());
        }
    }
    guard.finish_read()?;
    std::fs::remove_file(&snap.target.path)
        .map_err(|_| ApiError::from("Cannot remove config profile."))?;
    let after = store::snapshot(guard, home, probe).map_err(|_| unknown())?;
    if after.manifest != snap.manifest || after.effective.is_some() || after.spec.is_some() {
        return Err(unknown());
    }
    if probe != snap.file {
        store::check_path(&snap.target.path).map_err(|_| unknown())?;
        if regular_metadata_opt(&snap.target.path, "profile")
            .map_err(|_| unknown())?
            .is_some()
        {
            return Err(unknown());
        }
    }
    Ok(())
}

pub(crate) async fn delete_config_file(
    hub: &Arc<Hub>,
    file: String,
    cwd: String,
    expected_revision: Option<String>,
) -> Result<Value, ApiError> {
    with_store(hub, Access::Write, move |hub, dir, guard| {
        let home = effective_home(hub);
        let target = resolve_profile(dir, home, &file)?;
        let key = &target.state_key;
        // A broken local symlink in files[] may still be unregistered. Never
        // traverse it, remove the target, or fall back here for a subscription.
        if expected_revision.is_none()
            && !target.is_external
            && verify_regular_parents(dir, &target.path).is_ok()
            && std::fs::symlink_metadata(&target.path).is_ok_and(|m| m.is_symlink())
        {
            let mut manifest = load_manifest(dir)?;
            let identity = profile_identity(dir, &target.path);
            let bound = manifest.subscriptions.iter().any(|s| {
                resolve_profile(dir, home, &s.file)
                    .is_ok_and(|r| profile_identity(dir, &r.path) == identity)
            });
            if !bound && remove_from_files(dir, home, &mut manifest, key) {
                let active = active_profile(dir, home, &manifest)?;
                if profile_identity(dir, &active.path) == identity {
                    manifest.active = pick_next_active(guard, dir, home, &manifest, key)?;
                }
                save_manifest(guard, dir, &manifest)?;
                return after_write(hub, dir, guard, None, &cwd);
            }
        }
        let snap = store::snapshot(guard, home, &file)?;
        verify_revision(&snap, expected_revision.as_deref())?;
        let mut manifest = snap.manifest.clone();
        if snap.spec.is_none() {
            check_registration(dir, home, &snap)?;
        }
        let current = active_profile(dir, home, &manifest)?;
        let active = profile_identity(dir, &current.path) == profile_identity(dir, &target.path);
        let listed = remove_from_files(dir, home, &mut manifest, key);
        let tracked = listed || snap.spec.is_some() || (active && manifest.active.is_some());
        if !tracked && (target.is_external || (!active && snap.effective.is_none())) {
            return Err(ApiError::coded(ERR_NOT_FOUND, "Config profile not found."));
        }
        remove_from_subscriptions(dir, home, &mut manifest, key);
        if active {
            manifest.active = pick_next_active(guard, dir, home, &manifest, key)?;
        }
        let change_manifest = manifest != snap.manifest;
        let remove_file = !target.is_external && snap.effective.is_some();
        if !change_manifest && !remove_file {
            return build_info(hub, dir, guard, None, &cwd);
        }
        if snap.spec.is_some() {
            store::commit(
                guard,
                &snap,
                CommitPlan {
                    manifest,
                    state: None,
                    effective: if remove_file {
                        None
                    } else {
                        snap.effective.clone()
                    },
                },
            )?;
        } else {
            if remove_file && writable_local(&snap.target.path)?.is_none() {
                return Err(PatchError::Stale.into());
            }
            if change_manifest {
                save_manifest(guard, dir, &manifest)?;
            }
            if remove_file {
                // The registration may already have been removed by this call.
                // Keep the old file identity/bytes but require the new manifest.
                let mut expected = snap;
                expected.manifest = manifest;
                check_registration(dir, home, &expected)
                    .and_then(|()| remove_local(guard, home, &expected))
                    .map_err(|err| if change_manifest { unknown() } else { err })?;
            }
        }
        after_write(hub, dir, guard, None, &cwd)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ref-cfg-unit-{tag}-{}-{}",
            std::process::id(),
            crate::util::random_hex(6)
        ))
    }

    #[test]
    fn resolve_profile_validation() {
        let base = std::env::temp_dir();
        let cfg_dir_buf = base.join("ref-cfg-test");
        let home_buf = base.join("home-alice");
        let cfg_dir = cfg_dir_buf.as_path();
        let home = home_buf.as_path();

        let root = resolve_profile(cfg_dir, Some(home), "ref.json").unwrap();
        assert_eq!(root.display_file, "ref.json");
        assert!(!root.is_external);
        assert!(root.auto_discovered);

        let sub = resolve_profile(cfg_dir, Some(home), "profiles\\team.json").unwrap();
        assert_eq!(sub.display_file, "profiles/team.json");
        assert_eq!(sub.state_key, "profiles/team.json");
        assert!(!sub.is_external);
        assert!(!sub.auto_discovered);

        let bak = resolve_profile(cfg_dir, Some(home), "ref.json.42.bak").unwrap();
        assert_eq!(bak.display_file, "ref.json.42.bak");
        assert!(bak.auto_discovered);

        let jsonc = resolve_profile(cfg_dir, Some(home), "ref.jsonc").unwrap();
        assert_eq!(jsonc.display_file, "ref.jsonc");
        assert!(jsonc.auto_discovered);

        let expected_work = home.join("configs").join("work.jsonc");
        let expected_work_key = normalize_slashes(&expected_work.to_string_lossy());
        let ext_tilde = resolve_profile(cfg_dir, Some(home), "~/configs/work.jsonc").unwrap();
        assert_eq!(ext_tilde.display_file, "~/configs/work.jsonc");
        assert_eq!(ext_tilde.state_key, expected_work_key);
        assert!(ext_tilde.is_external);
        assert!(!ext_tilde.auto_discovered);

        let ext_abs = resolve_profile(cfg_dir, Some(home), &expected_work_key).unwrap();
        assert_eq!(ext_abs.state_key, ext_tilde.state_key);
        assert!(ext_abs.is_external);

        let team_bak = base.join("etc-ref").join("team.bak");
        let team_bak_str = normalize_slashes(&team_bak.to_string_lossy());
        let ext_bak = resolve_profile(cfg_dir, Some(home), &team_bak_str).unwrap();
        assert!(ext_bak.is_external);

        for slot in [
            "profiles.json",
            "subscriptions.txn",
            "subscriptions-state.json",
        ] {
            let file = format!("~/{slot}/team.json");
            assert!(resolve_profile(cfg_dir, Some(cfg_dir), &file).is_err());
            assert!(resolve_profile(cfg_dir, Some(home), &file).is_ok());
        }

        for bad in [
            "",
            "profiles.json",
            "subscriptions-state.json",
            "update-check.json",
            "opencode.json",
            "opencode.jsonc",
            "config.json",
            "ref.json.tmp.json",
            "profiles/opencode.json",
            "profiles/foo.tmp.json",
            "subscriptions-state.json/private.json",
            "profiles/.ref-subscriptions.private.json",
            "profiles/secret:alias.json",
            "ref.json.0.bak",
            "ref.json.01.bak",
            "ref.json.1000000.bak",
            "../ref.json",
            "profiles/../ref.json",
            "notes.txt",
            "~",
            "~/",
            "/tmp/bad.txt",
            "/tmp/bad.tmp.json",
        ] {
            assert!(
                resolve_profile(cfg_dir, Some(home), bad).is_err(),
                "accepted {bad:?}"
            );
        }
    }

    #[test]
    fn cleanup_incomplete_removes_only_regular_tmp_json_files() {
        let dir = tmp_dir("cleanup");
        std::fs::create_dir_all(&dir).unwrap();
        let keep_active = dir.join("ref.json");
        let keep_bak = dir.join("ref.json.1.bak");
        let stale_1 = dir.join("ref.json.tmp.json");
        let stale_2 = dir.join("ref.json.1.bak.tmp.json");
        let dir_tmp = dir.join("nested.tmp.json");
        std::fs::write(&keep_active, "{}\n").unwrap();
        std::fs::write(&keep_bak, "{}\n").unwrap();
        std::fs::write(&stale_1, "partial").unwrap();
        std::fs::write(&stale_2, "partial").unwrap();
        std::fs::create_dir_all(&dir_tmp).unwrap();

        #[cfg(unix)]
        let (sym_tmp, sym_target) = {
            let target = dir.join("outside.json");
            std::fs::write(&target, "important").unwrap();
            let link = dir.join("link.tmp.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            (link, target)
        };

        cleanup_incomplete(&dir);

        assert!(keep_active.exists());
        assert!(keep_bak.exists());
        assert!(!stale_1.exists());
        assert!(!stale_2.exists());
        assert!(dir_tmp.is_dir());
        #[cfg(unix)]
        {
            assert!(sym_tmp.symlink_metadata().is_ok());
            assert_eq!(std::fs::read_to_string(&sym_target).unwrap(), "important");
            // Symlinked config_dir itself must never be traversed by cleanup_incomplete.
            let real_dir = dir.join("real-cfg");
            std::fs::create_dir_all(&real_dir).unwrap();
            let inner_tmp = real_dir.join("ref.json.tmp.json");
            std::fs::write(&inner_tmp, "keep-behind-symlink").unwrap();
            let sym_dir = dir.join("sym-cfg");
            std::os::unix::fs::symlink(&real_dir, &sym_dir).unwrap();
            cleanup_incomplete(&sym_dir);
            assert!(inner_tmp.exists());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_cow_json_sets_permissions_cleans_stale_tmp_and_rejects_symlinks() {
        let root = tmp_dir("cow");
        let cfg_dir = root.join("config");
        let target = cfg_dir.join("ref.json");
        write_cow_json(&target, b"{\"a\":1}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"a\":1}\n");
        assert!(!cfg_dir.join("ref.json.tmp.json").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&cfg_dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // Stale regular .tmp.json is replaced cleanly.
        std::fs::write(cfg_dir.join("ref.json.tmp.json"), "stale").unwrap();
        write_cow_json(&target, b"{\"a\":2}\n").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"a\":2}\n");
        assert!(!cfg_dir.join("ref.json.tmp.json").exists());

        #[cfg(unix)]
        {
            let outside = root.join("secret.txt");
            std::fs::write(&outside, "keep").unwrap();
            let sym_target = cfg_dir.join("ref.json.1.bak");
            std::os::unix::fs::symlink(&outside, &sym_target).unwrap();
            assert!(write_cow_json(&sym_target, b"{}").is_err());
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");

            let sym_tmp = cfg_dir.join("ref.json.tmp.json");
            std::os::unix::fs::symlink(&outside, &sym_tmp).unwrap();
            assert!(write_cow_json(&target, b"{}").is_err());
            assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn local_stage_belongs_to_writer() {
        let root = tmp_dir("writers");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("shared.json");
        let old = b"{\"old\":true}";
        let new = b"{\"shared\":true}";
        write_local_cow(&path, old, || Ok(())).unwrap();

        // A is stopped mid-write, then after sync. Run B's actions while
        // A still has its open stage. No scheduling or timer assumptions.
        let mut a = LocalStage::new(&path).unwrap();
        a.file.write_all(&new[..4]).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                cleanup_incomplete(&root);
                assert_eq!(std::fs::read(&path).unwrap(), old);
                write_local_cow(&path, b"{}", || Ok(())).unwrap();
            });
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
        a.file.write_all(&new[4..]).unwrap();
        a.file.sync_all().unwrap();
        std::fs::remove_file(&path).unwrap();
        a.verify(new).unwrap();
        assert!(a.verify(old).is_err());
        drop(a);

        // New objects must not clobber a competitor, even past the last CAS.
        let mut a = LocalStage::new(&path).unwrap();
        a.file.write_all(new).unwrap();
        a.file.sync_all().unwrap();
        write_local_cow(&path, old, || Ok(())).unwrap();
        assert!(publish_new(&a.path, &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), old);
        drop(a);
        let late = write_local_cow(&path, new, || write_local_cow(&path, b"{}", || Ok(())));
        assert!(late.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");

        // Even an identical complete replacement of our scratch pathname
        // belongs to somebody else. It must neither be published nor cleaned.
        let legacy = root.join("shared.json.tmp.json");
        std::fs::write(&legacy, b"keep").unwrap();
        let mut other = None;
        let swapped = write_local_cow(&path, new, || {
            let tmp = std::fs::read_dir(&root)
                .unwrap()
                .flatten()
                .find(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with(".ref-subscriptions.")
                })
                .unwrap()
                .path();
            std::fs::rename(&tmp, root.join("moved")).unwrap();
            let mut impostor = create_stage(&tmp).unwrap();
            impostor.write_all(new).unwrap();
            other = Some(tmp);
            Ok(())
        });
        assert!(swapped.is_err());
        assert_eq!(std::fs::read(other.unwrap()).unwrap(), new);
        assert_eq!(std::fs::read(&legacy).unwrap(), b"keep");
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fallback_slot_must_survive_until_manifest_write() {
        for slot in [
            "profiles/q.json",
            ACTIVE_FILE,
            JSONC_OVERRIDE_FILE,
            "absent",
            "external",
        ] {
            for change in ["bytes", "identity", "missing", "link"] {
                if (!cfg!(unix) && change == "link") || (slot == "absent" && change != "bytes") {
                    continue;
                }
                let root = tmp_dir("slot");
                let dir = root.join("config");
                let deleted = "profiles/gone.json";
                write_cow_json(&dir.join(deleted), b"{}").unwrap();
                let mut manifest = ProfileManifest {
                    active: Some(deleted.into()),
                    ..Default::default()
                };
                let path = match slot {
                    "external" => root.join("shared/q.json"),
                    "absent" => dir.join(ACTIVE_FILE),
                    _ => dir.join(slot),
                };
                if slot == "external" || slot == "profiles/q.json" {
                    manifest.files.push(if slot == "external" {
                        normalize_slashes(&path.to_string_lossy())
                    } else {
                        slot.into()
                    });
                }
                if slot == JSONC_OVERRIDE_FILE {
                    write_cow_json(&dir.join(ACTIVE_FILE), b"{}").unwrap();
                }
                if slot != "absent" {
                    write_cow_json(&path, b"{}").unwrap();
                }
                let original = serde_json::to_vec(&manifest).unwrap();
                write_cow_json(&dir.join(PROFILES_FILE), &original).unwrap();
                let guard = store::lock(&dir, true).unwrap();
                let _old = store::snapshot(&guard, None, deleted).unwrap();
                manifest.active = pick_next_active(&guard, &dir, None, &manifest, deleted).unwrap();
                assert_eq!(manifest.active, manifest.files.first().cloned());
                match change {
                    "bytes" => std::fs::write(&path, b"{\"q\":1}").unwrap(),
                    "identity" => write_cow_json(&path, b"{}").unwrap(),
                    "missing" => std::fs::remove_file(&path).unwrap(),
                    #[cfg(unix)]
                    "link" => {
                        std::fs::remove_file(&path).unwrap();
                        std::os::unix::fs::symlink(dir.join(deleted), &path).unwrap();
                    }
                    _ => unreachable!(),
                }
                assert!(
                    store::write_manifest(&guard, &manifest).is_err(),
                    "{slot}: {change}"
                );
                assert_eq!(std::fs::read(dir.join(PROFILES_FILE)).unwrap(), original);
                assert_eq!(std::fs::read(dir.join(deleted)).unwrap(), b"{}");
                assert!(!dir.join("subscriptions.txn").exists());
                drop(guard);
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[test]
    fn env_scanning_and_profile_summaries() {
        let parsed = json!({
            "$name": "  Work  ",
            "model": "anthropic/claude-sonnet-4-5",
            "provider": {
                "anthropic": { "options": { "apiKey": "{env:PATH}" } },
                "openai": { "options": { "headers": { "X": "{env:MISSING_REF_TEST_ENV_999} {env:PATH}" } } }
            }
        });
        assert_eq!(extract_label(&parsed).as_deref(), Some("Work"));
        assert_eq!(
            summarize_profile(true, &parsed, None),
            "2 providers · anthropic/claude-sonnet-4-5"
        );
        assert_eq!(
            summarize_profile(false, &json!({}), None),
            "not created yet"
        );
        assert_eq!(
            summarize_profile(true, &Value::Null, Some("bad")),
            "syntax error"
        );

        let real_env = build_env_status(&parsed, false);
        assert_eq!(real_env.get("PATH"), Some(&true));
        assert_eq!(real_env.get("MISSING_REF_TEST_ENV_999"), Some(&false));

        let mock_env = build_env_status(&parsed, true);
        assert_eq!(mock_env.get("PATH"), Some(&false));

        let ws_doc =
            json!({ "a": "{env:BLANK_VAR}", "b": "{env:PADDED_VAR}", "c": "{env:EMPTY_VAR}" });
        let ws_env = build_env_status_with(&ws_doc, false, |k| match k {
            "BLANK_VAR" => Some("   \t\n ".into()),
            "PADDED_VAR" => Some("  sk-live  ".into()),
            "EMPTY_VAR" => Some(String::new()),
            _ => None,
        });
        assert_eq!(ws_env.get("BLANK_VAR"), Some(&false));
        assert_eq!(ws_env.get("PADDED_VAR"), Some(&true));
        assert_eq!(ws_env.get("EMPTY_VAR"), Some(&false));
    }
}
