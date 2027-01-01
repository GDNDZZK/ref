//! Direct Windows file helpers for managed installations and portable scratch cleanup.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, OsString};
use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use windows_sys::Wdk::Storage::FileSystem as nt;
use windows_sys::Wdk::System::SystemServices::{
    FILE_FS_FULL_SIZE_INFORMATION, RtlUpcaseUnicodeChar,
};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidA;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::{ErrorKind, MaintenanceError, R};

const MAX_COMPONENT: usize = 255;
const MAX_REL: usize = 1024;
const CONTROL: &str = ".ref-setup";
const WRITER: &str = "writer.lock";
pub(crate) const WRITER_BUSY: &str = "acquire writer.lock";

const READ: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const SHARE_RW: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
const SHARE_ALL: u32 = SHARE_RW | FILE_SHARE_DELETE;

const RETRIES: usize = 10;
const RETRY_DELAY: Duration = Duration::from_millis(100);

fn unsafe_path(stage: &'static str) -> MaintenanceError {
    MaintenanceError::new(ErrorKind::UnsafePath, stage)
}

fn conflict(stage: &'static str) -> MaintenanceError {
    MaintenanceError::new(ErrorKind::Conflict, stage)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct Rel(String);

impl Rel {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for Rel {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        parse_rel(&String::deserialize(de)?).map_err(|_| serde::de::Error::custom("invalid path"))
    }
}

// Use the OS's ordinal one-code-unit mapping, not Unicode case expansion.
fn ordinal(name: &str) -> Vec<u16> {
    name.encode_utf16()
        .map(|unit| unsafe { RtlUpcaseUnicodeChar(unit) })
        .collect()
}

fn device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap().trim_end_matches(' ');
    let upper = String::from_utf16_lossy(&ordinal(stem));
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return true;
    }
    let port = upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"));
    matches!(port, Some("¹" | "²" | "³"))
        || port.is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
}

fn component(name: &str) -> R<()> {
    let bad_char = |c: char| c.is_control() || "<>:\"/\\|?*".contains(c);
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.encode_utf16().count() > MAX_COMPONENT
        || name.chars().any(bad_char)
        || device_name(name)
    {
        return Err(unsafe_path("path component"));
    }
    Ok(())
}

pub fn parse_rel(raw: &str) -> R<Rel> {
    if raw.encode_utf16().count() > MAX_REL {
        return Err(unsafe_path("relative path length"));
    }
    if raw.contains('~') {
        return Err(unsafe_path("possible package short name"));
    }
    for part in raw.split('/') {
        component(part)?;
    }
    let top = ordinal(raw.split('/').next().unwrap());
    if [CONTROL, ".ref-backup", ".ref-update-staging"]
        .iter()
        .any(|reserved| top == ordinal(reserved))
        || top.starts_with(&ordinal(".ref-update-probe-"))
    {
        return Err(unsafe_path("reserved product path"));
    }
    Ok(Rel(raw.into()))
}

/// Include implicit directories without mistaking an explicit directory record
/// for a duplicate of the prefix that first introduced it.
pub fn validate_tree<'a>(
    files: impl IntoIterator<Item = &'a Rel>,
    dirs: impl IntoIterator<Item = &'a Rel>,
) -> R<()> {
    struct Entry<'a> {
        name: &'a str,
        index: usize,
        dir: bool,
        explicit: bool,
    }
    let mut tree = HashMap::new();
    let files = files.into_iter().map(|path| (path, false));
    let dirs = dirs.into_iter().map(|path| (path, true));
    for (path, is_dir) in files.chain(dirs) {
        let mut parent = 0;
        let mut parts = path.as_str().split('/').peekable();
        while let Some(name) = parts.next() {
            let leaf = parts.peek().is_none();
            let dir = !leaf || is_dir;
            let index = tree.len() + 1;
            let item = tree.entry((parent, ordinal(name))).or_insert(Entry {
                name,
                index,
                dir,
                explicit: false,
            });
            if item.name != name || item.dir != dir || leaf && item.explicit {
                return Err(conflict("duplicate or aliased path"));
            }
            item.explicit |= leaf;
            parent = item.index;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileId {
    pub volume: u64,
    pub id: [u8; 16],
}

fn win(ok: i32) -> R<()> {
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn nt_error(status: NTSTATUS) -> MaintenanceError {
    if matches!(status, STATUS_NOT_A_DIRECTORY | STATUS_FILE_IS_A_DIRECTORY) {
        return conflict("unexpected object type");
    }
    let code = unsafe { RtlNtStatusToDosError(status) };
    io::Error::from_raw_os_error(code as i32).into()
}

unsafe fn free_local(ptr: HLOCAL) -> R<()> {
    let failed = unsafe { LocalFree(ptr) };
    if !failed.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

// Only called on SIDs backed by a live token buffer.
unsafe fn sid_text(sid: PSID) -> R<String> {
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return Err(unsafe_path("invalid SID"));
    }
    let mut text = null_mut();
    win(unsafe { ConvertSidToStringSidA(sid, &mut text) })?;
    let result = unsafe { CStr::from_ptr(text.cast()) }.to_owned();
    unsafe { free_local(text.cast()) }?;
    result
        .into_string()
        .map_err(|_| unsafe_path("SID encoding"))
}

fn process_user(require_standard: bool) -> R<String> {
    #[repr(C)]
    struct UserBuffer {
        user: TOKEN_USER,
        sid: [u8; SECURITY_MAX_SID_SIZE as usize],
    }
    let mut handle = null_mut();
    win(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) })?;
    let token = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut len = 0;
    if require_standard {
        let mut elevation = TOKEN_ELEVATION::default();
        win(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenElevation,
                (&raw mut elevation).cast(),
                size_of_val(&elevation) as u32,
                &mut len,
            )
        })?;
        if elevation.TokenIsElevated != 0 {
            return Err(MaintenanceError::new(ErrorKind::Identity, "elevated token"));
        }
    }
    let mut buf = UserBuffer {
        user: TOKEN_USER::default(),
        sid: [0; SECURITY_MAX_SID_SIZE as usize],
    };
    win(unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut buf).cast(),
            size_of_val(&buf) as u32,
            &mut len,
        )
    })?;
    unsafe { sid_text(buf.user.User.Sid) }
}

pub(crate) fn user_sid() -> R<String> {
    process_user(true)
}

pub(crate) fn process_sid() -> R<String> {
    process_user(false)
}

// Pair each information class with its corresponding fixed-size Win32 type.
macro_rules! info {
    ($file:expr, $class:ident, $ty:ty) => {{
        let mut value = <$ty>::default();
        win(unsafe {
            GetFileInformationByHandleEx(
                $file.as_raw_handle(),
                $class,
                (&raw mut value).cast(),
                size_of::<$ty>() as u32,
            )
        })?;
        value
    }};
}

fn file_id(file: &File) -> R<FileId> {
    let info = info!(file, FileIdInfo, FILE_ID_INFO);
    let id = FileId {
        volume: info.VolumeSerialNumber,
        id: info.FileId.Identifier,
    };
    if id.id == [0; 16] || id.volume == 0 {
        return Err(unsafe_path("missing file identity"));
    }
    Ok(id)
}

fn wide_path(path: &Path) -> Vec<u16> {
    let mut units: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|u| {
            if u == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                u
            }
        })
        .collect();
    let verbatim = units.starts_with(&[b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16])
        || units.starts_with(&[b'\\' as u16, b'\\' as u16, b'.' as u16, b'\\' as u16]);
    let drive = units.len() >= 3
        && units[0] < 128
        && (units[0] as u8).is_ascii_alphabetic()
        && units[1] == u16::from(b':')
        && units[2] == u16::from(b'\\');
    let normalized = !path
        .components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir));
    if !verbatim && drive && normalized && units.len() >= 248 {
        let mut out = Vec::with_capacity(units.len() + 5);
        out.extend([b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16]);
        out.extend(units);
        out.push(0);
        return out;
    }
    units.push(0);
    units
}

fn open_handle(
    path: &Path,
    access: u32,
    share: u32,
    disposition: u32,
    flags: u32,
) -> io::Result<File> {
    let wide = wide_path(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            share,
            null(),
            disposition,
            flags,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn retry_io<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 1..RETRIES {
        match operation() {
            Err(err)
                if matches!(
                    err.raw_os_error().map(|c| c as u32),
                    Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
                ) =>
            {
                std::thread::sleep(RETRY_DELAY);
            }
            result => return result,
        }
    }
    operation()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Read,
    Modify,
    SlotRead,
    SlotWrite,
    TailSlot,
    // Uninstall only, after SlotRead reports Busy. Inno, not this metadata
    // handle, owns the deny-delete lock on its log.
    InnoData,
    Exclusive,
    RunRead,
}

#[derive(Debug)]
pub(crate) struct Node {
    file: File,
    path: PathBuf,
    id: FileId,
    dir: bool,
    mode: Mode,
}

impl Node {
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn id(&self) -> FileId {
        self.id
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.dir
    }

    pub(crate) fn empty(&self) -> R<bool> {
        only_children(self, &[])
    }
}

fn tail_slot(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str());
    let parent = path.parent().and_then(Path::file_name);
    matches!(name, Some("owner.0" | "owner.1")) && parent == Some(CONTROL.as_ref())
}

fn inno_data_path(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str());
    let parent = path.parent().and_then(Path::file_name);
    name.is_some_and(|n| n.starts_with("unins") && n.ends_with(".dat"))
        && parent == Some(CONTROL.as_ref())
}

fn check_mutation(node: &Node) -> R<()> {
    match node.mode {
        Mode::Modify | Mode::Exclusive => (),
        Mode::TailSlot if tail_slot(node.path()) => (),
        _ => return Err(unsafe_path("mutation requires a delete handle")),
    }
    check_movable(node)?;
    if node.is_dir() && !node.empty()? {
        return Err(conflict("nonempty directory"));
    }
    Ok(())
}

pub(crate) fn open(path: &Path, mode: Mode) -> R<Option<Node>> {
    if !path.is_absolute() {
        return Err(unsafe_path("absolute path required"));
    }
    if mode == Mode::TailSlot && !tail_slot(path) {
        return Err(unsafe_path("not an owner slot"));
    }
    if mode == Mode::InnoData && !inno_data_path(path) {
        return Err(unsafe_path("not an Inno uninstall log"));
    }
    let (access, share, flags, file_only) = match mode {
        Mode::Read => (READ, SHARE_RW, FILE_FLAG_BACKUP_SEMANTICS, false),
        Mode::SlotRead => (READ, SHARE_RW, 0, true),
        Mode::RunRead => (READ, FILE_SHARE_READ, 0, true),
        Mode::SlotWrite => (READ | FILE_GENERIC_WRITE, FILE_SHARE_READ, 0, true),
        Mode::TailSlot => (READ | FILE_GENERIC_WRITE | DELETE, FILE_SHARE_NONE, 0, true),
        Mode::InnoData => (FILE_READ_ATTRIBUTES | SYNCHRONIZE, SHARE_ALL, 0, true),
        Mode::Exclusive => (READ | DELETE, FILE_SHARE_NONE, 0, true),
        Mode::Modify => (
            READ | DELETE,
            FILE_SHARE_NONE,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            false,
        ),
    };
    let attempt = || open_handle(path, access, share, OPEN_EXISTING, flags);
    let opened = if mode == Mode::Modify {
        retry_io(attempt)
    } else {
        attempt()
    };
    let mut file = match opened {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.raw_os_error().map(|c| c as u32),
                Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
            ) =>
        {
            return Ok(None);
        }
        Err(err) => {
            let mut err: MaintenanceError = err.into();
            if mode == Mode::Exclusive
                && path.file_name() == Some(WRITER.as_ref())
                && err.kind == ErrorKind::Busy
            {
                err.stage = WRITER_BUSY;
            }
            return Err(err);
        }
    };
    let meta = info!(&file, FileStandardInfo, FILE_STANDARD_INFO);
    if file_only && meta.Directory {
        return Err(conflict("unexpected object type"));
    }
    if mode == Mode::Read && !meta.Directory {
        // Deny concurrent writes while hashing or reading an immutable file.
        let handle = unsafe { ReOpenFile(file.as_raw_handle(), READ, FILE_SHARE_READ, 0) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        file = unsafe { File::from_raw_handle(handle) };
    }
    let id = file_id(&file)?;
    Ok(Some(Node {
        file,
        path: path.to_path_buf(),
        id,
        dir: meta.Directory,
        mode,
    }))
}

fn probe_control(control: &Path, extra_flags: u32) -> R<bool> {
    let file = match open_handle(
        control,
        READ,
        SHARE_ALL,
        OPEN_EXISTING,
        FILE_FLAG_BACKUP_SEMANTICS | extra_flags,
    ) {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.raw_os_error().map(|c| c as u32),
                Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
            ) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(err.into()),
    };
    let meta = info!(&file, FileStandardInfo, FILE_STANDARD_INFO);
    if !meta.Directory {
        // Re-check file read access without FILE_FLAG_BACKUP_SEMANTICS so elevated
        // processes with SeBackupPrivilege do not bypass a deny-read ACE.
        let handle = unsafe { ReOpenFile(file.as_raw_handle(), READ, SHARE_ALL, extra_flags) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        drop(unsafe { File::from_raw_handle(handle) });
    }
    Ok(true)
}

/// Presence of `.ref-setup` selects managed mode; absence selects portable mode.
pub(crate) fn marker(app: &Path) -> R<bool> {
    if !app.is_absolute() {
        return Err(unsafe_path("marker root"));
    }
    let meta = std::fs::metadata(app)?;
    if !meta.is_dir() {
        return Err(conflict("marker ancestor"));
    }
    probe_control(&app.join(CONTROL), 0)
}

pub(crate) fn create(parent: &Node, name: &str, dir: bool) -> R<Node> {
    component(name)?;
    if !parent.is_dir() {
        return Err(conflict("expected directory"));
    }
    let path = parent.path().join(name);
    let file = if dir {
        std::fs::create_dir(&path)?;
        open_handle(
            &path,
            READ | DELETE,
            FILE_SHARE_NONE,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )?
    } else {
        open_handle(
            &path,
            READ | FILE_GENERIC_WRITE | DELETE,
            FILE_SHARE_NONE,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
        )?
    };
    let id = file_id(&file)?;
    Ok(Node {
        file,
        path,
        id,
        dir,
        mode: Mode::Modify,
    })
}

pub(crate) fn move_new(mut node: Node, parent: &Node, name: &str) -> R<Node> {
    component(name)?;
    if !parent.is_dir() {
        return Err(conflict("expected directory"));
    }
    if node.mode == Mode::TailSlot {
        return Err(unsafe_path("cannot move owner slot"));
    }
    if node.id.volume != parent.id.volume {
        return Err(unsafe_path("cross-volume move"));
    }
    let same_parent = node
        .path
        .parent()
        .is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(parent.path.as_os_str()));
    if same_parent {
        let current = node.path.file_name().and_then(|s| s.to_str());
        if current.is_some_and(|s| ordinal(s) == ordinal(name)) {
            return Err(conflict("rename aliases source"));
        }
    }
    let name16: Vec<_> = name.encode_utf16().collect();
    let bytes = name16.len() * size_of::<u16>();
    let offset = offset_of!(nt::FILE_RENAME_INFORMATION, FileName);
    let length = (offset + bytes).max(size_of::<nt::FILE_RENAME_INFORMATION>());
    let mut buf = vec![0u64; length.div_ceil(size_of::<u64>())];
    // Aligned storage for the native header and its variable-length UTF-16 tail.
    let request = buf.as_mut_ptr().cast::<nt::FILE_RENAME_INFORMATION>();
    unsafe {
        (*request).Anonymous.ReplaceIfExists = false;
        if !same_parent {
            (*request).RootDirectory = parent.file().as_raw_handle();
        }
        (*request).FileNameLength = bytes as u32;
        let dest = buf.as_mut_ptr().byte_add(offset).cast::<u16>();
        dest.copy_from_nonoverlapping(name16.as_ptr(), name16.len());
    }

    for attempt in 1..=RETRIES {
        check_mutation(&node)?;
        let mut io = IO_STATUS_BLOCK::default();
        let status = unsafe {
            nt::NtSetInformationFile(
                node.file.as_raw_handle(),
                &mut io,
                request.cast(),
                length as u32,
                nt::FileRenameInformation,
            )
        };
        if status == STATUS_SUCCESS {
            break;
        }
        let transient = matches!(status, STATUS_SHARING_VIOLATION | STATUS_ACCESS_DENIED);
        if !transient || attempt == RETRIES {
            return Err(nt_error(status));
        }
        std::thread::sleep(RETRY_DELAY);
    }

    node.path = parent.path().join(name);
    Ok(node)
}

pub(crate) fn remove(node: Node) -> R<()> {
    check_mutation(&node)?;
    delete_file(&node.file)
}

fn delete_file(file: &File) -> R<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // The filesystem checks directory emptiness again when setting disposition.
    win(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        )
    })
}

/// Query one name at a time on an already-open directory handle.
pub(crate) fn only_children(node: &Node, allowed: &[&str]) -> R<bool> {
    if !node.is_dir() {
        return Err(conflict("expected directory"));
    }
    let mut restart = true;
    while let Some(name) = next_child(&node.file, &mut restart)? {
        if !allowed.iter().any(|s| name == *s) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn next_child(file: &File, restart: &mut bool) -> R<Option<OsString>> {
    loop {
        let mut io = IO_STATUS_BLOCK::default();
        const ENTRY_BYTES: usize = size_of::<nt::FILE_NAMES_INFORMATION>() + MAX_COMPONENT * 2;
        let mut buf = [0u64; ENTRY_BYTES.div_ceil(size_of::<u64>())];
        let status = unsafe {
            nt::NtQueryDirectoryFile(
                file.as_raw_handle(),
                null_mut(),
                None,
                null(),
                &mut io,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                nt::FileNamesInformation,
                true,
                null(),
                *restart,
            )
        };
        if status == STATUS_NO_MORE_FILES {
            return Ok(None);
        }
        if status != STATUS_SUCCESS {
            return Err(nt_error(status));
        }
        *restart = false;
        let item = unsafe { &*buf.as_ptr().cast::<nt::FILE_NAMES_INFORMATION>() };
        let bytes = item.FileNameLength as usize;
        let offset = offset_of!(nt::FILE_NAMES_INFORMATION, FileName);
        let invalid = bytes == 0 || bytes % 2 != 0 || offset + bytes > io.Information;
        if invalid || io.Information > size_of_val(&buf) {
            return Err(unsafe_path("invalid directory entry"));
        }
        let name = unsafe {
            let start = buf.as_ptr().byte_add(offset).cast::<u16>();
            std::slice::from_raw_parts(start, bytes / 2)
        };
        let name = OsString::from_wide(name);
        if name != "." && name != ".." {
            return Ok(Some(name));
        }
    }
}

const PORTABLE_DEPTH: usize = 128;
const PORTABLE_ITEMS: usize = 2 * crate::package::MAX_ENTRIES;

#[derive(Debug)]
pub(crate) struct PortableItem {
    rel: PathBuf,
    id: FileId,
    pub(crate) dir: bool,
}

fn portable_leaf_name(name: &str) -> R<()> {
    component(name)?;
    let key = ordinal(name);
    if [CONTROL, "git", ".git"].iter().any(|s| ordinal(s) == key) {
        return Err(unsafe_path("protected portable path"));
    }
    Ok(())
}

fn path_components_ci(path: &Path) -> Vec<String> {
    let text = path.to_string_lossy();
    let trimmed = text.strip_prefix(r"\\?\").unwrap_or(&text);
    trimmed
        .split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

fn is_reparse_point(file: &File) -> R<bool> {
    let basic = info!(file, FileBasicInfo, FILE_BASIC_INFO);
    Ok(basic.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

fn open_portable_entry(path: &Path, delete: bool) -> R<Option<(File, FileId, bool)>> {
    if !path.is_absolute() {
        return Err(unsafe_path("absolute path required"));
    }
    let (access, share) = if delete {
        (READ | DELETE, FILE_SHARE_NONE)
    } else {
        (READ, SHARE_RW)
    };
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    let file = match open_handle(path, access, share, OPEN_EXISTING, flags) {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.raw_os_error().map(|c| c as u32),
                Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
            ) =>
        {
            return Ok(None);
        }
        Err(err) => return Err(err.into()),
    };
    if is_reparse_point(&file)? {
        return Err(unsafe_path("reparse point"));
    }
    let meta = info!(&file, FileStandardInfo, FILE_STANDARD_INFO);
    let id = file_id(&file)?;
    Ok(Some((file, id, meta.Directory)))
}

pub(crate) fn portable_id(path: &Path) -> R<Option<FileId>> {
    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
        portable_leaf_name(name)?;
    }
    Ok(open_portable_entry(path, false)?.map(|(_, id, _)| id))
}

/// Reject overlap with a registered managed installation before touching portable scratch.
pub(crate) fn exclude_portable(path: &Path, registered: Option<&Path>) -> R<()> {
    let Some(registered) = registered else {
        return Ok(());
    };
    let a = path_components_ci(path);
    let b = path_components_ci(registered);
    if !a.is_empty() && !b.is_empty() && a.iter().zip(&b).all(|(x, y)| x == y) {
        return Err(conflict("registered installation path"));
    }
    let Some((_, app_id, app_dir)) = open_portable_entry(registered, false)? else {
        return Ok(());
    };
    if !app_dir {
        return Err(conflict("registered installation type"));
    }
    let Some((_, target_id, _)) = open_portable_entry(path, false)? else {
        return Ok(());
    };
    if target_id == app_id {
        return Err(conflict("registered installation identity"));
    }
    Ok(())
}

fn check_portable_limit(count: usize, rel: &Path, full: &Path) -> R<()> {
    let too_long = full.as_os_str().encode_wide().count() >= i16::MAX as usize;
    if count >= PORTABLE_ITEMS || rel.components().count() > PORTABLE_DEPTH || too_long {
        return Err(unsafe_path("portable tree limit"));
    }
    Ok(())
}

fn has_control_child(dir: &Path) -> R<bool> {
    probe_control(&dir.join(CONTROL), FILE_FLAG_OPEN_REPARSE_POINT)
}

/// Root first, then descendants in parent-first order. Missing target yields [].
pub(crate) fn walk_portable(path: &Path) -> R<Vec<PortableItem>> {
    if !path.is_absolute() {
        return Err(unsafe_path("absolute path required"));
    }
    if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
        portable_leaf_name(name)?;
    }
    let Some((root_file, root_id, root_dir)) = open_portable_entry(path, false)? else {
        return Ok(Vec::new());
    };
    if root_dir && has_control_child(path)? {
        return Err(unsafe_path("installation marker"));
    }
    let mut seen = HashSet::from([root_id]);
    let mut stack = Vec::new();
    let root_item = PortableItem {
        rel: PathBuf::new(),
        id: root_id,
        dir: root_dir,
    };
    if root_dir {
        stack.push((root_file, PathBuf::new(), true));
    }
    let mut items = vec![root_item];
    while let Some((parent_file, parent_rel, restart)) = stack.last_mut() {
        let Some(name) = next_child(parent_file, restart)? else {
            stack.pop();
            continue;
        };
        let name = name
            .to_str()
            .ok_or_else(|| unsafe_path("portable name encoding"))?;
        portable_leaf_name(name)?;
        let rel = parent_rel.join(name);
        let full = path.join(&rel);
        check_portable_limit(items.len(), &rel, &full)?;
        let (file, id, dir) = open_portable_entry(&full, false)?
            .ok_or_else(|| conflict("portable item disappeared"))?;
        if dir && has_control_child(&full)? {
            return Err(unsafe_path("installation marker"));
        }
        if !seen.insert(id) {
            return Err(conflict("duplicate portable identity"));
        }
        let item = PortableItem {
            rel: rel.clone(),
            id,
            dir,
        };
        if dir {
            stack.push((file, rel, true));
        }
        items.push(item);
    }
    Ok(items)
}

pub(crate) fn remove_portable(root: &Path, item: &PortableItem) -> R<()> {
    let path = if item.rel.as_os_str().is_empty() {
        root.to_owned()
    } else {
        root.join(&item.rel)
    };
    let (file, id, dir) =
        open_portable_entry(&path, true)?.ok_or_else(|| conflict("portable item disappeared"))?;
    if id != item.id || dir != item.dir {
        return Err(conflict("portable item changed"));
    }
    let mut restart = true;
    if item.dir && next_child(&file, &mut restart)?.is_some() {
        return Err(conflict("nonempty portable directory"));
    }
    delete_file(&file)
}

pub(crate) fn check_movable(node: &Node) -> R<()> {
    let basic = info!(node.file(), FileBasicInfo, FILE_BASIC_INFO);
    if basic.FileAttributes & FILE_ATTRIBUTE_READONLY != 0 {
        return Err(conflict("read-only item"));
    }
    Ok(())
}

pub(crate) fn free_space(node: &Node) -> R<u64> {
    let mut info = FILE_FS_FULL_SIZE_INFORMATION::default();
    let mut io = IO_STATUS_BLOCK::default();
    let status = unsafe {
        nt::NtQueryVolumeInformationFile(
            node.file().as_raw_handle(),
            &mut io,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            nt::FileFsFullSizeInformation,
        )
    };
    if status != STATUS_SUCCESS {
        return Err(nt_error(status));
    }
    let unit = u64::from(info.BytesPerSector) * u64::from(info.SectorsPerAllocationUnit);
    u64::try_from(info.CallerAvailableAllocationUnits)
        .ok()
        .and_then(|units| units.checked_mul(unit))
        .ok_or_else(|| unsafe_path("invalid volume size"))
}

pub(crate) fn check_writer(file: &File, path: &Path, id: FileId) -> R<()> {
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
        return Err(unsafe_path("writer access"));
    }
    if path.file_name() != Some(WRITER.as_ref()) {
        return Err(unsafe_path("unexpected writer path"));
    }
    let meta = info!(file, FileStandardInfo, FILE_STANDARD_INFO);
    if meta.Directory || file_id(file)? != id {
        return Err(conflict("writer identity"));
    }
    for access in [FILE_READ_DATA, FILE_WRITE_DATA, DELETE] {
        match open_handle(path, access | SYNCHRONIZE, SHARE_ALL, OPEN_EXISTING, 0) {
            Err(err) if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => continue,
            Err(err) => return Err(err.into()),
            Ok(_) => return Err(conflict("writer not exclusive")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
    use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;

    use super::*;

    #[test]
    fn relative_paths_are_checked_again_on_deserialization() {
        let good = parse_rel("组件 1/文档.txt").unwrap();
        let json = serde_json::to_string(&good).unwrap();
        assert_eq!(serde_json::from_str::<Rel>(&json).unwrap(), good);
        for raw in [
            "",
            "/a",
            "x//y",
            "x/",
            "x/.",
            "../a",
            "c:foo",
            "C:/file",
            r"x\y",
            r"\\?\C:\file",
            "docs/file:stream",
            "trailing /a",
            "bad./x",
            "?",
            "x\n",
            "Nul .txt",
            "bin/COM³.exe",
            "conout$",
            "LPT9",
            "SHORT~1.TXT",
            ".ref-SETUP/x",
            ".ref-backup",
            ".REF-update-staging/tmp",
            ".ref-update-probe-1-2",
        ] {
            assert!(parse_rel(raw).is_err(), "{raw:?}");
            let json = serde_json::to_string(raw).unwrap();
            assert!(serde_json::from_str::<Rel>(&json).is_err(), "{raw:?}");
        }
        assert!(parse_rel(&"📦".repeat(128)).is_err());
        let segment = "x".repeat(210);
        assert!(parse_rel(&[segment.as_str(); 5].join("/")).is_err());
    }

    #[test]
    fn tree_rejects_duplicate_names_and_conflicting_implicit_parents() {
        let a = parse_rel("文档/É/a").unwrap();
        let b = parse_rel("文档/é/b").unwrap();
        let dir = parse_rel("文档/É").unwrap();
        assert!(validate_tree([&a], [&dir]).is_ok());
        assert!(validate_tree([&a, &b], []).is_err());
        assert!(validate_tree([&a, &dir], []).is_err());
        assert!(validate_tree([&dir, &a], []).is_err());
        assert!(validate_tree([&a, &a], []).is_err());
        assert!(validate_tree([], [&dir, &dir]).is_err());
    }

    fn sandbox() -> PathBuf {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());
        let base = open(&local, Mode::Read).unwrap().unwrap();
        let name = format!("ref 测试 {:032x}", rand::random::<u128>());
        let created = create(&base, &name, true).unwrap();
        created.path().to_owned()
    }

    fn get(path: &Path, mode: Mode) -> Node {
        open(path, mode).unwrap().unwrap()
    }

    #[test]
    fn marker_scope() {
        let root = sandbox();
        let app = root.join("Tools~Preview");
        assert!(marker(&app).is_err());
        assert!(parse_rel("Tools~Preview/readme").is_err());
        fs::create_dir(&app).unwrap();
        assert!(!marker(&app).unwrap());
        let file = app.join(".ReF-SeTuP");
        fs::write(&file, b"residue").unwrap();
        assert!(marker(&app).unwrap());
        assert!(marker(&file).is_err());
        fs::remove_file(file).unwrap();
        fs::remove_dir(app).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn portable_tree_is_bounded_and_no_follow() {
        let root = sandbox();
        let tree = root.join("docs~preview");
        let rel = Path::new("entry");
        check_portable_limit(PORTABLE_ITEMS - 1, rel, &tree.join(rel)).unwrap();
        assert!(check_portable_limit(PORTABLE_ITEMS, rel, &tree.join(rel)).is_err());
        let long = PathBuf::from("📦".repeat(16384));
        assert!(check_portable_limit(1, rel, &long).is_err());
        assert!(walk_portable(&tree).unwrap().is_empty());
        fs::create_dir(&tree).unwrap();
        let git = tree.join("GiT");
        fs::create_dir(&git).unwrap();
        assert!(walk_portable(&tree).is_err());
        fs::remove_dir(git).unwrap();

        let mut path = tree.clone();
        for _ in 0..PORTABLE_DEPTH {
            path.push("d");
            fs::create_dir(&path).unwrap();
        }
        assert_eq!(walk_portable(&tree).unwrap().len(), PORTABLE_DEPTH + 1);
        let extra = path.join("extra");
        fs::write(&extra, b"kept").unwrap();
        assert!(walk_portable(&tree).is_err());
        fs::remove_file(extra).unwrap();
        for _ in 0..PORTABLE_DEPTH {
            fs::remove_dir(&path).unwrap();
            assert!(path.pop());
        }
        fs::remove_dir(tree).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn portable_nested_install_is_untouched() {
        let root = sandbox();
        let sibling = root.join("docs2");
        let git = root.join("git");
        fs::create_dir(&sibling).unwrap();
        fs::create_dir(&git).unwrap();
        let guard = get(&git, Mode::Modify);
        for name in ["docs", ".ref-update-staging", ".ref-backup"] {
            let tree = root.join(name);
            let extracted = tree.join("extracted");
            let app = extracted.join("ref");
            for dir in [&tree, &extracted, &app] {
                fs::create_dir(dir).unwrap();
            }
            let marker = app.join(".Ref-SETUP");
            let personal = app.join("keep");
            fs::write(&personal, b"kept").unwrap();
            let id = portable_id(&personal).unwrap().unwrap();
            fs::write(&marker, b"residue").unwrap();
            assert!(walk_portable(&tree).is_err());
            assert!(walk_portable(&extracted).is_err());
            exclude_portable(&sibling, Some(&app)).unwrap();
            assert_eq!(walk_portable(&sibling).unwrap().len(), 1);
            fs::remove_file(marker).unwrap();
            for overlap in [&tree, &extracted, &app, &personal] {
                assert!(exclude_portable(overlap, Some(&app)).is_err());
            }
            assert_eq!(portable_id(&personal).unwrap(), Some(id));
            assert_eq!(fs::read(&personal).unwrap(), b"kept");
            fs::remove_file(personal).unwrap();
            for dir in [app, extracted, tree] {
                fs::remove_dir(dir).unwrap();
            }
        }
        drop(guard);
        fs::remove_dir(git).unwrap();
        fs::remove_dir(sibling).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn portable_removal_rechecks_the_snapshot() {
        let root = sandbox();
        let tree = root.join("scratch");
        let dir = tree.join("docs");
        let path = dir.join("file");
        fs::create_dir(&tree).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(&path, b"original").unwrap();
        let busy = get(&path, Mode::Exclusive);
        assert_eq!(walk_portable(&tree).unwrap_err().kind, ErrorKind::Busy);
        drop(busy);
        let entries = walk_portable(&tree).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries[0].rel.as_os_str().is_empty());
        assert_eq!(entries[2].rel, Path::new(r"docs\file"));
        let leaf = &entries[2];
        let file = walk_portable(&path).unwrap();
        assert_eq!(file.len(), 1);
        assert!(!file[0].dir);
        assert_eq!(leaf.id, file[0].id);

        let saved = tree.join("saved");
        fs::rename(&path, &saved).unwrap();
        fs::write(&path, b"original").unwrap();
        assert!(remove_portable(&tree, leaf).is_err());
        fs::remove_file(&path).unwrap();
        fs::rename(saved, &path).unwrap();

        let entries = walk_portable(&tree).unwrap();
        let added = tree.join("not in snapshot");
        fs::write(&added, b"new").unwrap();
        for item in entries[1..].iter().rev() {
            remove_portable(&tree, item).unwrap();
        }
        assert!(remove_portable(&tree, &entries[0]).is_err());
        assert_eq!(fs::read(&added).unwrap(), b"new");
        fs::remove_file(added).unwrap();
        remove_portable(&tree, &entries[0]).unwrap();
        assert!(walk_portable(&tree).unwrap().is_empty());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn read_only_preflight_preserves_attributes() {
        let root = sandbox();
        let path = root.join("old");
        fs::write(&path, b"old").unwrap();
        let original = fs::metadata(&path).unwrap().permissions();
        let mut locked = original.clone();
        locked.set_readonly(true);
        fs::set_permissions(&path, locked).unwrap();
        let item = get(&path, Mode::Read);
        assert_eq!(check_movable(&item).unwrap_err().kind, ErrorKind::Conflict);
        assert!(item.file().metadata().unwrap().permissions().readonly());
        drop(item);
        fs::set_permissions(&path, original).unwrap();
        check_movable(&get(&path, Mode::Modify)).unwrap();
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn retains_personal_files_and_never_moves_or_removes_a_nonempty_directory() {
        let root = sandbox();
        let app = get(&root, Mode::Read);
        assert!(free_space(&app).unwrap() > 0);
        assert!(app.empty().unwrap());
        assert!(!marker(&root).unwrap());
        assert!(create(&app, "../outside", true).is_err());
        assert!(
            open(&root.join("missing/child"), Mode::Read)
                .unwrap()
                .is_none()
        );
        drop(create(&app, CONTROL, true).unwrap());
        assert!(marker(&root).unwrap());
        assert!(only_children(&app, &[CONTROL]).unwrap());

        let dir = root.join("docs");
        drop(create(&app, "docs", true).unwrap());
        assert!(!only_children(&app, &[CONTROL]).unwrap());
        let personal = dir.join("mine.txt");
        fs::write(&personal, b"mine").unwrap();
        let pinned = get(&personal, Mode::Read);
        assert!(fs::write(&personal, b"replacement").is_err());
        let before = pinned.id();
        drop(pinned);

        let docs = get(&dir, Mode::Modify);
        assert!(!docs.empty().unwrap());
        assert!(move_new(docs, &app, "backup").is_err());
        let err = remove(get(&dir, Mode::Modify)).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Conflict);
        assert_eq!(before, get(&personal, Mode::Read).id());
        assert_eq!(fs::read(&personal).unwrap(), b"mine");
        fs::remove_file(personal).unwrap();
        remove(get(&dir, Mode::Modify)).unwrap();
        remove(get(&root.join(CONTROL), Mode::Modify)).unwrap();
        drop(app);
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn move_requires_a_free_destination_and_preserves_the_verified_id() {
        let root = sandbox();
        let app = get(&root, Mode::Read);
        let source = root.join("stage");
        let target = root.join("docs");
        let dir = create(&app, "stage", true).unwrap();
        let id = dir.id();
        let dir = move_new(dir, &app, "docs").unwrap();
        assert_eq!(dir.id(), id);
        drop(dir);
        let docs = get(&target, Mode::Read);
        let dest = target.join("product");
        fs::write(&dest, b"existing").unwrap();
        let resident = get(&dest, Mode::Read).id();
        assert!(create(&docs, "PRODUCT", false).is_err());
        let stage = create(&app, "stage", false).unwrap();
        stage.file().write_all(b"existing").unwrap();
        stage.file().sync_all().unwrap();
        let id = stage.id();
        assert!(move_new(stage, &docs, "product").is_err());
        assert_eq!(get(&dest, Mode::Read).id(), resident);
        assert_eq!(fs::read(&dest).unwrap(), b"existing");
        fs::rename(&dest, target.join("retained")).unwrap();
        let stage = get(&source, Mode::Modify);
        let published = move_new(stage, &docs, "product").unwrap();
        assert_eq!(published.id(), id);
        assert_ne!(id, resident);
        assert_eq!(published.path(), dest);
        assert!(fs::rename(&dest, &source).is_err());
        remove(published).unwrap();
        fs::rename(target.join("retained"), &dest).unwrap();
        let replacement = get(&dest, Mode::Modify);
        assert_ne!(id, replacement.id());
        assert_eq!(resident, replacement.id());
        drop(replacement);
        fs::remove_file(dest).unwrap();
        drop(docs);
        remove(get(&target, Mode::Modify)).unwrap();
        drop(app);
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn links_and_named_streams_are_allowed() {
        let root = sandbox();
        let path = root.join("original");
        let link = root.join("link");
        fs::write(&path, b"private").unwrap();
        fs::hard_link(&path, &link).unwrap();
        assert_eq!(get(&path, Mode::Read).id(), get(&link, Mode::Read).id());
        fs::remove_file(&link).unwrap();
        let ads = root.join("original:notes");
        fs::write(&ads, b"retained").unwrap();
        assert!(open(&path, Mode::Read).unwrap().is_some());
        assert!(open(&path, Mode::Modify).unwrap().is_some());
        assert_eq!(fs::read(&path).unwrap(), b"private");
        assert_eq!(fs::read(&ads).unwrap(), b"retained");
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn a_busy_lock_is_not_missing_and_inheritance_requires_the_same_object() {
        let root = sandbox();
        let path = root.join("writer.lock");
        fs::write(&path, b"").unwrap();
        let read = get(&path, Mode::RunRead);
        let id = read.id();
        assert!(check_writer(read.file(), &path, id).is_err());
        let err = open(&path, Mode::Exclusive).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Busy);
        assert_eq!(err.stage, WRITER_BUSY);
        assert!(remove(read).is_err());
        let lock = get(&path, Mode::Exclusive);
        let inherited = lock.file().try_clone().unwrap();
        drop(lock);
        check_writer(&inherited, &path, id).unwrap();
        assert!(open(&path, Mode::Read).is_err());
        drop(inherited);
        remove(get(&path, Mode::Exclusive)).unwrap();
        assert!(open(&path, Mode::Read).unwrap().is_none());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn unrelated_sharing_errors_are_not_writer_contention() {
        let root = sandbox();
        let path = root.join("run.lock");
        fs::write(&path, []).unwrap();
        let run = get(&path, Mode::Exclusive);
        let err = open(&path, Mode::Exclusive).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Busy);
        assert_ne!(err.stage, WRITER_BUSY);
        drop(run);
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn tail_slot_reserves_only_existing_control_slots() {
        let root = sandbox();
        let control = root.join(CONTROL);
        fs::create_dir(&control).unwrap();
        for path in [
            root.join("owner.0"),
            control.join("owner.2"),
            control.join(WRITER),
        ] {
            assert!(open(&path, Mode::TailSlot).is_err());
        }
        for name in ["owner.0", "owner.1"] {
            let path = control.join(name);
            assert!(open(&path, Mode::TailSlot).unwrap().is_none());
            fs::write(&path, b"slot").unwrap();
            let read = get(&path, Mode::Read);
            let id = read.id();
            assert_eq!(
                open(&path, Mode::TailSlot).unwrap_err().kind,
                ErrorKind::Busy
            );
            drop(read);
            let reserved = get(&path, Mode::TailSlot);
            assert_eq!(reserved.id(), id);
            assert!(open(&path, Mode::SlotRead).is_err());
            reserved.file().write_all(b"tail").unwrap();
            reserved.file().sync_all().unwrap();
            remove(reserved).unwrap();
        }
        fs::remove_dir(control).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn exclusive_inno_log_allows_identity_checks_but_not_content_or_deletion() {
        use std::io::Read;
        use std::os::windows::fs::OpenOptionsExt;

        let root = sandbox();
        let control = root.join(CONTROL);
        fs::create_dir(&control).unwrap();
        let path = control.join("unins007.dat");
        fs::write(&path, b"log").unwrap();
        let id = get(&path, Mode::SlotRead).id();
        let inno = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_NONE)
            .open(&path)
            .unwrap();
        let busy = open(&path, Mode::SlotRead).unwrap_err();
        assert_eq!(busy.kind, ErrorKind::Busy);
        let log = get(&path, Mode::InnoData);
        assert_eq!(log.id(), id);
        assert!(log.file().read_exact(&mut [0]).is_err());
        assert!(remove(log).is_err());
        assert!(open(&control.join("owner.0"), Mode::InnoData).is_err());
        assert!(open(&root.join("unins007.dat"), Mode::InnoData).is_err());
        drop(inno);
        assert_eq!(fs::read(&path).unwrap(), b"log");
        fs::remove_file(path).unwrap();
        fs::remove_dir(control).unwrap();
        fs::remove_dir(root).unwrap();
    }

    fn descriptor(sddl: &str) -> PSECURITY_DESCRIPTOR {
        let wide: Vec<_> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        win(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })
        .unwrap();
        descriptor
    }

    #[test]
    fn denied_access_is_not_absence() {
        let root = sandbox();
        let path = root.join(CONTROL);
        let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // Deny file data read while allowing deletion of this new test object.
        let user = process_user(false).unwrap();
        let descriptor = descriptor(&format!("D:P(D;;0x1;;;WD)(A;;FA;;;{user})"));
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                DELETE,
                SHARE_ALL,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        assert_ne!(raw, INVALID_HANDLE_VALUE);
        drop(unsafe { File::from_raw_handle(raw) });
        unsafe { free_local(descriptor) }.unwrap();
        let err = open(&path, Mode::Read).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert_eq!(err.code, Some(ERROR_ACCESS_DENIED as i32));
        assert_eq!(
            marker(&root).unwrap_err().code,
            Some(ERROR_ACCESS_DENIED as i32)
        );
        assert_eq!(
            walk_portable(&root).unwrap_err().code,
            Some(ERROR_ACCESS_DENIED as i32)
        );
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn ancestor_junction_is_followed_but_portable_scratch_does_not_traverse_junctions() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = sandbox();
        let outside = root.join("outside");
        let link = root.join("link");
        fs::create_dir(&outside).unwrap();
        fs::create_dir(&link).unwrap();
        fs::write(outside.join("sentinel"), b"untouched").unwrap();
        let handle = fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&link)
            .unwrap();
        // REPARSE_DATA_BUFFER (mount point), with both names NUL-terminated.
        let target: Vec<_> = outside.as_os_str().encode_wide().collect();
        let nt: Vec<_> = r"\??\"
            .encode_utf16()
            .chain(target.iter().copied())
            .collect();
        let mut data = vec![0u16; 8];
        data[0] = IO_REPARSE_TAG_MOUNT_POINT as u16;
        data[1] = (IO_REPARSE_TAG_MOUNT_POINT >> 16) as u16;
        data[5] = (nt.len() * 2) as u16;
        data[6] = data[5] + 2;
        data[7] = (target.len() * 2) as u16;
        data.extend(nt);
        data.push(0);
        data.extend(target);
        data.push(0);
        data[2] = (data.len() * 2 - 8) as u16;
        let mut returned = 0;
        win(unsafe {
            DeviceIoControl(
                handle.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        })
        .unwrap();
        drop(handle);
        // Normal opens follow ancestor junctions cleanly.
        let via_junction = get(&link.join("sentinel"), Mode::Read);
        assert_eq!(
            via_junction.id(),
            get(&outside.join("sentinel"), Mode::Read).id()
        );
        drop(via_junction);
        // Portable scratch traversal still refuses to follow a junction into external trees.
        assert!(walk_portable(&root).is_err());
        assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"untouched");
        fs::remove_dir(link).unwrap();
        fs::remove_file(outside.join("sentinel")).unwrap();
        fs::remove_dir(outside).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
