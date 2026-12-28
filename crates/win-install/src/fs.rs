//! The transaction layer matches recorded parent IDs, file IDs and hashes. Keep
//! that exact Node alive through the operation; never reopen a mutation by name.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Components, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use windows_sys::Wdk::Foundation::{NtQueryObject, OBJECT_ATTRIBUTES, ObjectBasicInformation};
use windows_sys::Wdk::Storage::FileSystem as nt;
use windows_sys::Wdk::System::SystemServices::{
    FILE_FS_FULL_SIZE_INFORMATION, RtlUpcaseUnicodeChar,
};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidA, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

use crate::{ErrorKind, MaintenanceError, R};

const MAX_COMPONENT: usize = 255;
const MAX_REL: usize = 1024;
const CONTROL: &str = ".ref-setup";
const WRITER: &str = "writer.lock";
pub(crate) const WRITER_BUSY: &str = "acquire writer.lock";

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
    if matches!(status, STATUS_REPARSE | STATUS_REPARSE_POINT_ENCOUNTERED) {
        return unsafe_path("reparse point");
    }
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

// Only called on SIDs backed by a live token buffer or a security descriptor.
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

fn trusted(sid: &str, user: &str) -> bool {
    const SYSTEM: &str = "S-1-5-18";
    const ADMINS: &str = "S-1-5-32-544";
    const INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
    sid == user || matches!(sid, SYSTEM | ADMINS | INSTALLER)
}

// Conservative allow-list. Do not assume deny ACEs cancel an untrusted grant.
// The volume root may grant creation of unrelated sibling directories.
unsafe fn check_dacl(owner: PSID, dacl: *mut ACL, user: &str, volume_root: bool) -> R<()> {
    let owner = unsafe { sid_text(owner) }?;
    if !trusted(&owner, user) {
        return Err(unsafe_path("untrusted owner"));
    }
    if dacl.is_null() || unsafe { IsValidAcl(dacl) } == 0 {
        return Err(unsafe_path("missing or invalid DACL"));
    }
    let mut writes = GENERIC_ALL
        | GENERIC_WRITE
        | WRITE_DAC
        | WRITE_OWNER
        | DELETE
        | FILE_DELETE_CHILD
        | FILE_WRITE_ATTRIBUTES
        | FILE_WRITE_EA
        | FILE_WRITE_DATA;
    if !volume_root {
        writes |= FILE_APPEND_DATA;
    }
    let count = unsafe { (*dacl).AceCount };
    for i in 0..count {
        let mut ace = null_mut();
        win(unsafe { GetAce(dacl, u32::from(i), &mut ace) })?;
        let header = unsafe { &*ace.cast::<ACE_HEADER>() };
        let children_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
        if children_only && volume_root {
            continue;
        }
        match u32::from(header.AceType) {
            ACCESS_DENIED_ACE_TYPE => continue,
            ACCESS_ALLOWED_ACE_TYPE => (),
            _ => return Err(unsafe_path("unsupported DACL entry")),
        }
        if usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() {
            return Err(unsafe_path("invalid allow entry"));
        }
        let allow = ace.cast::<ACCESS_ALLOWED_ACE>();
        if unsafe { (*allow).Mask } & writes == 0 {
            continue;
        }
        let sid = unsafe { (&raw mut (*allow).SidStart).cast() };
        let sid = unsafe { sid_text(sid) }?;
        const CREATOR_OWNER: &str = "S-1-3-0";
        if !trusted(&sid, user) && !(children_only && sid == CREATOR_OWNER) {
            return Err(unsafe_path("untrusted write access"));
        }
    }
    Ok(())
}

fn check_acl(file: &File, user: &str, volume_root: bool) -> R<()> {
    let mut owner = null_mut();
    let mut dacl = null_mut();
    let mut descriptor = null_mut();
    let result = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    if result != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(result as i32).into());
    }
    // GetSecurityInfo owns both pointers through this one allocation.
    let result = unsafe { check_dacl(owner, dacl, user, volume_root) };
    unsafe { free_local(descriptor) }?;
    result
}

fn absolute(path: &Path) -> R<String> {
    let text = path.to_str().ok_or_else(|| unsafe_path("path encoding"))?;
    let text = text
        .strip_prefix(r"\\?\")
        .unwrap_or(text)
        .replace('/', r"\");
    let bytes = text.as_bytes();
    if text.encode_utf16().count() >= i16::MAX as usize {
        return Err(unsafe_path("absolute path length"));
    }
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
        return Err(unsafe_path("local drive path required"));
    }
    if bytes.len() > 3 {
        for name in text[3..].split('\\') {
            component(name)?;
        }
    }
    Ok(text)
}

fn final_name(file: &File, flags: u32, capacity: usize) -> R<Vec<u16>> {
    let mut buf = vec![0; capacity];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buf.as_mut_ptr(),
            capacity as u32,
            flags | FILE_NAME_NORMALIZED,
        )
    } as usize;
    if len == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if len >= capacity {
        return Err(unsafe_path("unexpected final path length"));
    }
    buf.truncate(len);
    Ok(buf)
}

fn exact_path(file: &File, path: &Path) -> R<()> {
    let expected: Vec<_> = r"\\?\"
        .encode_utf16()
        .chain(path.as_os_str().encode_wide())
        .collect();
    if final_name(file, VOLUME_NAME_DOS, expected.len() + 1)? != expected {
        return Err(unsafe_path("path alias or case mismatch"));
    }
    Ok(())
}

const READ: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const SHARE_RW: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
const SHARE_ALL: u32 = SHARE_RW | FILE_SHARE_DELETE;

fn drive_root(drive: &str, managed: bool) -> R<File> {
    let name: Vec<_> = drive.encode_utf16().chain([0]).collect();
    let kind = unsafe { GetDriveTypeW(name.as_ptr()) };
    if !matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE) {
        return Err(unsafe_path("not a local disk"));
    }
    let file = OpenOptions::new()
        .read(true)
        .access_mode(if managed { READ | READ_CONTROL } else { READ })
        .share_mode(SHARE_RW)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(drive)?;
    exact_path(&file, Path::new(drive))?;

    // A substituted drive may denote a subdirectory rather than a volume root.
    let guid = final_name(&file, VOLUME_NAME_GUID, 64)?;
    let guid = String::from_utf16_lossy(&guid);
    let volume = guid
        .strip_prefix(r"\\?\Volume{")
        .and_then(|s| s.strip_suffix(r"}\"));
    if !volume.is_some_and(|s| s.len() == 36 && !s.contains('\\')) {
        return Err(unsafe_path("not a volume root"));
    }
    if managed && !ntfs(&file)? {
        return Err(unsafe_path("NTFS required"));
    }
    Ok(file)
}

fn ntfs(file: &File) -> R<bool> {
    let mut name = [0; 32];
    win(unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            name.as_mut_ptr(),
            name.len() as u32,
        )
    })?;
    Ok(name[..5].iter().copied().eq("NTFS\0".encode_utf16()))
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

fn attributes(file: &File) -> R<()> {
    const UNSAFE: u32 = FILE_ATTRIBUTE_DEVICE
        | FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    let basic = info!(file, FileBasicInfo, FILE_BASIC_INFO);
    if basic.FileAttributes & UNSAFE != 0 {
        return Err(unsafe_path("device, reparse point or placeholder"));
    }
    Ok(())
}

fn check_case(file: &File) -> R<()> {
    let info = info!(file, FileCaseSensitiveInfo, FILE_CASE_SENSITIVE_INFO);
    if info.Flags != 0 {
        return Err(unsafe_path("case-sensitive directory"));
    }
    Ok(())
}

fn check_streams(file: &File, dir: bool) -> R<()> {
    // NTFS directories have no default data stream. Files must have exactly
    // one, so a buffer too short for the list is also evidence of an ADS.
    let mut buf = [0u64; 8];
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStreamInfo,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        return match err.raw_os_error().map(|n| n as u32) {
            Some(ERROR_HANDLE_EOF) if dir => Ok(()),
            Some(ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER) => Err(unsafe_path("extra streams")),
            _ => Err(err.into()),
        };
    }
    let entry = unsafe { &*buf.as_ptr().cast::<FILE_STREAM_INFO>() };
    const DEFAULT: &str = "::$DATA";
    if dir || entry.NextEntryOffset != 0 || entry.StreamNameLength as usize != DEFAULT.len() * 2 {
        return Err(unsafe_path("extra streams"));
    }
    let name = unsafe {
        let ptr = buf
            .as_ptr()
            .byte_add(offset_of!(FILE_STREAM_INFO, StreamName));
        std::slice::from_raw_parts(ptr.cast::<u16>(), DEFAULT.len())
    };
    if !name.iter().copied().eq(DEFAULT.encode_utf16()) {
        return Err(unsafe_path("unexpected stream"));
    }
    Ok(())
}

fn inspect(file: &File, path: &Path, user: &str, root: bool) -> R<(FileId, bool)> {
    let identity = inspect_object(file, path)?;
    check_acl(file, user, root)?;
    Ok(identity)
}

fn inspect_object(file: &File, path: &Path) -> R<(FileId, bool)> {
    attributes(file)?;
    let meta = info!(file, FileStandardInfo, FILE_STANDARD_INFO);
    if meta.DeletePending || !meta.Directory && meta.NumberOfLinks != 1 {
        return Err(unsafe_path("pending deletion or hard link"));
    }
    if meta.Directory {
        check_case(file)?;
    }
    check_streams(file, meta.Directory)?;
    exact_path(file, path)?;
    Ok((file_id(file)?, meta.Directory))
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
    Probe,
}

#[derive(Debug)]
struct Pinned {
    file: File,
    path: PathBuf,
    id: FileId,
    dir: bool,
}

#[derive(Debug)]
pub(crate) struct Node {
    leaf: Arc<Pinned>,
    parents: Vec<Arc<Pinned>>,
    mode: Mode,
}

impl Node {
    pub(crate) fn file(&self) -> &File {
        &self.leaf.file
    }

    pub(crate) fn id(&self) -> FileId {
        self.leaf.id
    }

    pub(crate) fn path(&self) -> &Path {
        &self.leaf.path
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.leaf.dir
    }

    pub(crate) fn ancestor(&self, path: &Path) -> Option<FileId> {
        let normalized = absolute(path).ok()?;
        self.parents
            .iter()
            .find(|p| p.path == Path::new(&normalized))
            .map(|p| p.id)
    }

    pub(crate) fn empty(&self) -> R<bool> {
        only_children(self, &[])
    }

    fn check(&self) -> R<()> {
        let user = process_user(false)?;
        let chain = self.parents.iter().chain([&self.leaf]);
        for (depth, pin) in chain.enumerate() {
            let actual = inspect(&pin.file, &pin.path, &user, depth == 0)?;
            if actual != (pin.id, pin.dir) {
                return Err(conflict("object changed"));
            }
        }
        Ok(())
    }

    fn child_chain(&self, name: &str) -> R<Vec<Arc<Pinned>>> {
        component(name)?;
        if !self.is_dir() || self.mode != Mode::Read {
            return Err(unsafe_path("unpinned destination"));
        }
        self.check()?;
        if self.parents.is_empty() {
            // Before creating directly on a volume, also check inherited grants.
            check_acl(self.file(), &process_user(false)?, false)?;
        }
        let mut parents = self.parents.clone();
        parents.push(self.leaf.clone());
        Ok(parents)
    }

    fn check_mutation(&self) -> R<()> {
        match self.mode {
            Mode::Modify | Mode::Exclusive => (),
            Mode::TailSlot if tail_slot(self.path()) => (),
            _ => return Err(unsafe_path("mutation requires a delete handle")),
        }
        self.check()?;
        check_movable(self)?;
        if self.is_dir() && !self.empty()? {
            return Err(conflict("nonempty directory"));
        }
        Ok(())
    }
}

// ObjectName is exactly one validated component relative to a live parent.
// Synchronous opens keep the borrowed inputs valid through completion.
fn relative(
    parent: &File,
    name: &str,
    access: u32,
    share: u32,
    disposition: u32,
    kind: u32,
) -> Result<File, NTSTATUS> {
    let mut name: Vec<_> = name.encode_utf16().collect();
    let bytes = u16::try_from(name.len() * size_of::<u16>()).map_err(|_| STATUS_NAME_TOO_LONG)?;
    let string = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_mut_ptr(),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &string,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    // OBJ_DONT_REPARSE applies to every open. FILE_DIRECTORY_FILE has a
    // narrower set of documented compatible options than an ordinary file.
    let mut options = kind | nt::FILE_SYNCHRONOUS_IO_NONALERT;
    if kind != nt::FILE_DIRECTORY_FILE {
        options |= nt::FILE_OPEN_REPARSE_POINT | nt::FILE_OPEN_NO_RECALL;
    }
    let status = unsafe {
        nt::NtCreateFile(
            &mut handle,
            access,
            &attrs,
            &mut io,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options,
            null(),
            0,
        )
    };
    if status != STATUS_SUCCESS {
        return Err(status);
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

const RETRIES: usize = 10;
const RETRY_DELAY: Duration = Duration::from_millis(100);

fn retry<T>(mut operation: impl FnMut() -> Result<T, NTSTATUS>) -> Result<T, NTSTATUS> {
    for _ in 1..RETRIES {
        match operation() {
            Err(STATUS_SHARING_VIOLATION | STATUS_ACCESS_DENIED) => std::thread::sleep(RETRY_DELAY),
            result => return result,
        }
    }
    operation()
}

fn tail_slot(path: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str());
    let parent = path.parent().and_then(Path::file_name);
    matches!(name, Some("owner.0" | "owner.1")) && parent == Some(CONTROL.as_ref())
}

fn existing(parent: &File, name: &str, mode: Mode) -> Result<File, NTSTATUS> {
    const ACCESS: u32 = READ | READ_CONTROL;
    let (access, share) = match mode {
        // Rename requires an internal write open of the destination directory.
        // Deny delete; tighten to read-only sharing for files in open().
        Mode::Read | Mode::SlotRead => (ACCESS, SHARE_RW),
        Mode::RunRead => (ACCESS, FILE_SHARE_READ),
        Mode::SlotWrite => (ACCESS | FILE_GENERIC_WRITE, FILE_SHARE_READ),
        Mode::TailSlot => (ACCESS | FILE_GENERIC_WRITE | DELETE, FILE_SHARE_NONE),
        Mode::InnoData => (FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE, SHARE_ALL),
        Mode::Exclusive | Mode::Modify => (ACCESS | DELETE, FILE_SHARE_NONE),
        Mode::Probe => (ACCESS, SHARE_ALL),
    };
    let kind = match mode {
        Mode::Read | Mode::Modify | Mode::Probe => 0,
        _ => nt::FILE_NON_DIRECTORY_FILE,
    };
    let attempt = || relative(parent, name, access, share, nt::FILE_OPEN, kind);
    if mode == Mode::Modify {
        retry(attempt)
    } else {
        attempt()
    }
}

pub(crate) fn open(path: &Path, mode: Mode) -> R<Option<Node>> {
    let path = absolute(path)?;
    if mode == Mode::TailSlot && !tail_slot(Path::new(&path)) {
        return Err(unsafe_path("not an owner slot"));
    }
    if mode == Mode::InnoData {
        let mut parts = path.rsplit('\\');
        let file = parts.next().unwrap();
        let log = file.starts_with("unins") && file.ends_with(".dat");
        if !log || parts.next() != Some(CONTROL) {
            return Err(unsafe_path("not an Inno uninstall log"));
        }
    }
    if path.len() == 3 && mode != Mode::Read {
        return Err(unsafe_path("volume root is not a managed item"));
    }
    let user = process_user(false)?;
    let drive = &path[..3];
    let file = drive_root(drive, true)?;
    let mut current = PathBuf::from(drive);
    let (volume, dir) = inspect(&file, &current, &user, true)?;
    let mut leaf = Arc::new(Pinned {
        file,
        path: current.clone(),
        id: volume,
        dir,
    });
    let mut parents = Vec::new();
    let mut parts = path[3..].split('\\').filter(|s| !s.is_empty()).peekable();
    while let Some(name) = parts.next() {
        let ancestor = parts.peek().is_some();
        let access = if ancestor { Mode::Read } else { mode };
        let mut file = match existing(&leaf.file, name, access) {
            Ok(file) => file,
            Err(STATUS_OBJECT_NAME_NOT_FOUND) => return Ok(None),
            Err(status) => {
                let mut err = nt_error(status);
                if access == Mode::Exclusive && name == WRITER && err.kind == ErrorKind::Busy {
                    err.stage = WRITER_BUSY;
                }
                return Err(err);
            }
        };
        if !ancestor && mode == Mode::Read {
            let meta = info!(file, FileStandardInfo, FILE_STANDARD_INFO);
            if !meta.Directory {
                // The first open still pins the name while acquiring deny-write.
                file = existing(&leaf.file, name, Mode::RunRead).map_err(nt_error)?;
            }
        }
        current.push(name);
        let (id, dir) = inspect(&file, &current, &user, false)?;
        if id.volume != volume.volume || ancestor && !dir {
            return Err(unsafe_path("invalid ancestor or volume"));
        }
        parents.push(leaf);
        leaf = Arc::new(Pinned {
            file,
            path: current.clone(),
            id,
            dir,
        });
    }
    Ok(Some(Node {
        leaf,
        parents,
        mode,
    }))
}

fn probe_root(app: &Path) -> R<(PathBuf, Components<'_>)> {
    let mut parts = app.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(unsafe_path("marker root"));
    };
    match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => (),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share)
            if !server.is_empty() && !share.is_empty() =>
        {
            ()
        }
        _ => return Err(unsafe_path("marker prefix")),
    }
    if parts.next() != Some(Component::RootDir) {
        return Err(unsafe_path("marker root"));
    }
    let mut root = prefix.as_os_str().to_owned();
    root.push(r"\");
    Ok((root.into(), parts))
}

fn probe_ancestor(dir: &File) -> R<()> {
    attributes(dir)?;
    if !info!(dir, FileStandardInfo, FILE_STANDARD_INFO).Directory {
        return Err(conflict("marker ancestor"));
    }
    Ok(())
}

fn check_probe_name(dir: &File, name: &str) -> R<()> {
    // A custom 8.3 alias need not contain '~'. Avoid unrelated SMB normalization queries.
    const DOS_STEM: usize = 8;
    const DOS_EXT: usize = 3;
    let (stem, ext) = name.split_once('.').unwrap_or((name, ""));
    let possible_alias =
        stem.encode_utf16().count() <= DOS_STEM && ext.encode_utf16().count() <= DOS_EXT;
    if !possible_alias && ordinal(name) != ordinal(CONTROL) {
        return Ok(());
    }
    let path = final_name(dir, VOLUME_NAME_NONE, i16::MAX as usize + 1)?;
    let path = OsString::from_wide(&path);
    let actual = Path::new(&path)
        .file_name()
        .ok_or_else(|| unsafe_path("marker name"))?;
    if actual
        .as_encoded_bytes()
        .eq_ignore_ascii_case(CONTROL.as_bytes())
    {
        return Err(unsafe_path("reserved product location"));
    }
    Ok(())
}

fn probe_directory(root: File, parts: Components<'_>) -> R<Vec<File>> {
    probe_ancestor(&root)?;
    let mut chain = vec![root];
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(unsafe_path("marker ancestor"));
        };
        let name = name
            .to_str()
            .ok_or_else(|| unsafe_path("marker encoding"))?;
        if name.contains(['\0', ':', '/', '\\']) {
            return Err(unsafe_path("marker component"));
        }
        let parent = chain.last().unwrap();
        let access = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let next = relative(parent, name, access, SHARE_RW, nt::FILE_OPEN, 0).map_err(nt_error)?;
        probe_ancestor(&next)?;
        check_probe_name(&next, name)?;
        chain.push(next);
    }
    Ok(chain)
}

/// Registration comparisons require a local, unaliased directory, not its DACL.
pub(crate) fn directory_id(app: &Path) -> R<FileId> {
    let path = absolute(app)?;
    let app = Path::new(&path);
    let (_, parts) = probe_root(app)?;
    let chain = probe_directory(drive_root(&path[..3], false)?, parts)?;
    let dir = chain.last().unwrap();
    exact_path(dir, app)?;
    file_id(dir)
}

/// Absence is a launch hint only. Do not require local media, NTFS or a trusted DACL.
pub(crate) fn marker(app: &Path) -> R<bool> {
    let (root, parts) = probe_root(app)?;
    let root = OpenOptions::new()
        .read(true)
        .access_mode(FILE_READ_ATTRIBUTES | SYNCHRONIZE)
        .share_mode(SHARE_RW)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root)?;
    let chain = probe_directory(root, parts)?;
    let dir = chain.last().unwrap();
    // Filesystems without per-directory case sensitivity may not expose this class.
    if let Err(err) = check_case(dir) {
        match err.code.map(|n| n as u32) {
            Some(ERROR_INVALID_PARAMETER | ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => (),
            _ => return Err(err),
        }
    }
    has_marker(dir)
}

fn has_marker(dir: &File) -> R<bool> {
    match relative(dir, CONTROL, READ, SHARE_ALL, nt::FILE_OPEN, 0) {
        Ok(_) => Ok(true),
        Err(STATUS_OBJECT_NAME_NOT_FOUND) => Ok(false),
        Err(status) => Err(nt_error(status)),
    }
}

pub(crate) fn create(parent: &Node, name: &str, dir: bool) -> R<Node> {
    let parents = parent.child_chain(name)?;
    let mut access = READ | READ_CONTROL | DELETE;
    let kind = if dir {
        nt::FILE_DIRECTORY_FILE
    } else {
        access |= FILE_GENERIC_WRITE;
        nt::FILE_NON_DIRECTORY_FILE
    };
    let file = relative(
        parent.file(),
        name,
        access,
        FILE_SHARE_NONE,
        nt::FILE_CREATE,
        kind,
    )
    .map_err(nt_error)?;
    let path = parent.path().join(name);
    let (id, actual) = inspect(&file, &path, &process_user(false)?, false)?;
    if id.volume != parent.id().volume || dir != actual {
        return Err(unsafe_path("unexpected created item"));
    }
    let leaf = Arc::new(Pinned {
        file,
        path,
        id,
        dir,
    });
    Ok(Node {
        leaf,
        parents,
        mode: Mode::Modify,
    })
}

pub(crate) fn move_new(mut node: Node, parent: &Node, name: &str) -> R<Node> {
    if node.mode == Mode::TailSlot {
        return Err(unsafe_path("cannot move owner slot"));
    }
    let parents = parent.child_chain(name)?;
    if node.id().volume != parent.id().volume {
        return Err(unsafe_path("cross-volume move"));
    }
    let same_parent = node.parents.last().is_some_and(|p| p.id == parent.id());
    if same_parent {
        let current = node.path().file_name().and_then(|s| s.to_str());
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
        if attempt > 1 {
            parent.check()?;
        }
        node.check_mutation()?;
        let mut io = IO_STATUS_BLOCK::default();
        let status = unsafe {
            nt::NtSetInformationFile(
                node.file().as_raw_handle(),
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

    let leaf = Arc::get_mut(&mut node.leaf).ok_or_else(|| conflict("pinned source"))?;
    leaf.path = parent.path().join(name);
    node.parents = parents;
    node.check_mutation()?;
    Ok(node)
}

pub(crate) fn remove(node: Node) -> R<()> {
    node.check_mutation()?;
    delete_file(node.file())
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

/// Query one name at a time. Never open a child or descend into a personal tree.
pub(crate) fn only_children(node: &Node, allowed: &[&str]) -> R<bool> {
    if !node.is_dir() || node.parents.is_empty() || node.mode == Mode::Probe {
        return Err(conflict("expected directory"));
    }
    let mut restart = true;
    while let Some(name) = next_child(node.file(), &mut restart)? {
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
    parents: Arc<[FileId]>,
}

// Keep portable handles separate from Nodes: they do not carry managed ACL proofs.
struct PortablePin {
    _parents: Vec<File>,
    file: File,
    item: PortableItem,
}

#[derive(Clone, Copy)]
enum PortableAccess<'a> {
    Inspect,
    Registered,
    Delete(&'a PortableItem),
}

fn portable_name(name: &str) -> R<()> {
    component(name)?;
    let key = ordinal(name);
    if [CONTROL, "git", ".git"].iter().any(|s| ordinal(s) == key) {
        return Err(unsafe_path("protected portable path"));
    }
    Ok(())
}

fn portable_object(file: &File, path: &Path, volume: u64) -> R<(FileId, bool)> {
    let (id, dir) = inspect_object(file, path)?;
    if id.volume != volume || dir && has_marker(file)? {
        return Err(unsafe_path("portable volume or installation marker"));
    }
    Ok((id, dir))
}

fn portable_pin(path: &str, access: PortableAccess<'_>) -> R<Option<PortablePin>> {
    let mut current = PathBuf::from(&path[..3]);
    let mut file = drive_root(&path[..3], false)?;
    let (mut id, mut dir) = inspect_object(&file, &current)?;
    let mut parents = Vec::new();
    let mut ids = Vec::new();
    let mut parts = path[3..].split('\\').peekable();
    while let Some(name) = parts.next() {
        portable_name(name)?;
        if let PortableAccess::Delete(expected) = access
            && expected.parents.get(ids.len()) != Some(&id)
        {
            return Err(conflict("portable ancestor changed"));
        }
        if !dir || has_marker(&file)? {
            return Err(unsafe_path("portable ancestor"));
        }
        let leaf = parts.peek().is_none();
        let (rights, share) = if leaf && matches!(access, PortableAccess::Delete(_)) {
            (READ | DELETE, FILE_SHARE_NONE)
        } else {
            (READ, SHARE_RW)
        };
        let next = match relative(&file, name, rights, share, nt::FILE_OPEN, 0) {
            Ok(next) => next,
            Err(STATUS_OBJECT_NAME_NOT_FOUND) if leaf => return Ok(None),
            Err(status) => return Err(nt_error(status)),
        };
        parents.push(file);
        ids.push(id);
        current.push(name);
        file = next;
        let volume = id.volume;
        (id, dir) = inspect_object(&file, &current)?;
        if id.volume != volume {
            return Err(unsafe_path("portable volume changed"));
        }
    }
    if !matches!(access, PortableAccess::Registered) && dir && has_marker(&file)? {
        return Err(unsafe_path("installation marker"));
    }
    let item = PortableItem {
        rel: PathBuf::new(),
        id,
        dir,
        parents: ids.into(),
    };
    Ok(Some(PortablePin {
        _parents: parents,
        file,
        item,
    }))
}

pub(crate) fn portable_id(path: &Path) -> R<Option<FileId>> {
    Ok(portable_pin(&absolute(path)?, PortableAccess::Inspect)?.map(|pin| pin.item.id))
}

/// Reject overlap in either direction before enumerating or deleting anything.
pub(crate) fn exclude_portable(path: &Path, registered: Option<&Path>) -> R<()> {
    let Some(registered) = registered else {
        return Ok(());
    };
    let path = absolute(path)?;
    let registered = absolute(registered)?;
    let overlaps = path
        .split('\\')
        .zip(registered.split('\\'))
        .all(|(a, b)| ordinal(a) == ordinal(b));
    if overlaps {
        return Err(conflict("registered installation path"));
    }
    let app = portable_pin(&registered, PortableAccess::Registered)?
        .ok_or_else(|| conflict("missing registered installation"))?;
    if !app.item.dir {
        return Err(conflict("registered installation type"));
    }
    let Some(target) = portable_pin(&path, PortableAccess::Inspect)? else {
        return Ok(());
    };
    if target.item.id == app.item.id
        || target.item.parents.contains(&app.item.id)
        || app.item.parents.contains(&target.item.id)
    {
        return Err(conflict("registered installation identity"));
    }
    Ok(())
}

struct PortableDir {
    file: File,
    rel: PathBuf,
    chain: Arc<[FileId]>,
    restart: bool,
}

impl PortableDir {
    fn new(file: File, item: &PortableItem) -> Self {
        let mut chain = item.parents.to_vec();
        chain.push(item.id);
        Self {
            file,
            rel: item.rel.clone(),
            chain: chain.into(),
            restart: true,
        }
    }
}

fn check_portable_limit(count: usize, rel: &Path, full: &Path) -> R<()> {
    let too_long = full.as_os_str().encode_wide().count() >= i16::MAX as usize;
    if count >= PORTABLE_ITEMS || rel.components().count() > PORTABLE_DEPTH || too_long {
        return Err(unsafe_path("portable tree limit"));
    }
    Ok(())
}

/// Root first, then descendants in parent-first order. Only a missing leaf yields [].
pub(crate) fn walk_portable(path: &Path) -> R<Vec<PortableItem>> {
    let path = absolute(path)?;
    let Some(root) = portable_pin(&path, PortableAccess::Inspect)? else {
        return Ok(Vec::new());
    };
    let volume = root.item.id.volume;
    let mut seen = HashSet::from([root.item.id]);
    let mut stack = Vec::new();
    if root.item.dir {
        stack.push(PortableDir::new(root.file, &root.item));
    }
    let mut items = vec![root.item];
    while let Some(parent) = stack.last_mut() {
        let Some(name) = next_child(&parent.file, &mut parent.restart)? else {
            stack.pop();
            continue;
        };
        let name = name
            .to_str()
            .ok_or_else(|| unsafe_path("portable name encoding"))?;
        portable_name(name)?;
        let rel = parent.rel.join(name);
        let full = Path::new(&path).join(&rel);
        check_portable_limit(items.len(), &rel, &full)?;
        let file =
            relative(&parent.file, name, READ, SHARE_RW, nt::FILE_OPEN, 0).map_err(nt_error)?;
        let (id, dir) = portable_object(&file, &full, volume)?;
        if !seen.insert(id) {
            return Err(conflict("duplicate portable identity"));
        }
        let item = PortableItem {
            rel,
            id,
            dir,
            parents: parent.chain.clone(),
        };
        if dir {
            stack.push(PortableDir::new(file, &item));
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
    let pin = portable_pin(&absolute(&path)?, PortableAccess::Delete(item))?
        .ok_or_else(|| conflict("portable item disappeared"))?;
    let depth_changed = pin.item.parents.len() != item.parents.len();
    if depth_changed || pin.item.id != item.id || pin.item.dir != item.dir {
        return Err(conflict("portable item changed"));
    }
    let mut restart = true;
    if item.dir && next_child(&pin.file, &mut restart)?.is_some() {
        return Err(conflict("nonempty portable directory"));
    }
    delete_file(&pin.file)
}

/// Ask for the directory rights without creating probes or changing its DACL.
pub(crate) fn writable(dir: &Node) -> R<()> {
    check_add_rights(dir, FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY)
}

pub(crate) fn can_add(parent: &Node, dir: bool) -> R<()> {
    check_add_rights(
        parent,
        if dir {
            FILE_ADD_SUBDIRECTORY
        } else {
            FILE_ADD_FILE
        },
    )
}

pub(crate) fn check_movable(node: &Node) -> R<()> {
    let basic = info!(node.file(), FileBasicInfo, FILE_BASIC_INFO);
    if basic.FileAttributes & FILE_ATTRIBUTE_READONLY != 0 {
        return Err(conflict("read-only item"));
    }
    Ok(())
}

fn check_add_rights(dir: &Node, add: u32) -> R<()> {
    if !dir.is_dir() || dir.mode != Mode::Read {
        return Err(unsafe_path("expected a pinned directory"));
    }
    dir.check()?;
    let rights = add | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let file = if let Some(parent) = dir.parents.last() {
        let name = dir
            .path()
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| unsafe_path("directory name"))?;
        relative(&parent.file, name, rights, SHARE_RW, nt::FILE_OPEN, 0).map_err(nt_error)?
    } else {
        let handle = unsafe {
            ReOpenFile(
                dir.file().as_raw_handle(),
                rights,
                SHARE_RW,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error().into());
        }
        unsafe { File::from_raw_handle(handle) }
    };
    attributes(&file)?;
    if file_id(&file)? != dir.id() {
        return Err(conflict("directory changed"));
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
    // PUBLIC_OBJECT_BASIC_INFORMATION from winternl.h. A metadata-only handle
    // need not participate in share checks; reject it even when a writer is busy.
    #[repr(C)]
    #[derive(Default)]
    struct ObjectBasicInfo {
        attributes: u32,
        granted_access: u32,
        handle_count: u32,
        pointer_count: u32,
        reserved: [u32; 10],
    }
    let mut object = ObjectBasicInfo::default();
    let status = unsafe {
        NtQueryObject(
            file.as_raw_handle(),
            ObjectBasicInformation,
            (&raw mut object).cast(),
            size_of_val(&object) as u32,
            null_mut(),
        )
    };
    if status != STATUS_SUCCESS {
        return Err(nt_error(status));
    }
    let required = READ | DELETE | READ_CONTROL;
    let disk = unsafe { GetFileType(file.as_raw_handle()) } == FILE_TYPE_DISK;
    if !disk || object.granted_access & required != required {
        return Err(unsafe_path("writer access"));
    }
    let path = PathBuf::from(absolute(path)?);
    if path.file_name() != Some(WRITER.as_ref()) {
        return Err(unsafe_path("unexpected writer path"));
    }
    let actual = inspect(file, &path, &process_user(false)?, false)?;
    if actual != (id, false) {
        return Err(conflict("writer identity"));
    }
    let parent = path.parent().ok_or_else(|| unsafe_path("writer path"))?;
    let parent = open(parent, Mode::Read)?.ok_or_else(|| conflict("writer parent"))?;
    for access in [FILE_READ_DATA, FILE_WRITE_DATA, DELETE] {
        let kind = nt::FILE_NON_DIRECTORY_FILE;
        match relative(
            parent.file(),
            WRITER,
            access | SYNCHRONIZE,
            SHARE_ALL,
            nt::FILE_OPEN,
            kind,
        ) {
            Err(STATUS_SHARING_VIOLATION) => continue,
            Err(status) => return Err(nt_error(status)),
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

    // No recursive cleanup, even in tests. Every fixture removes its own leaves.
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
        for prefix in [r"Z:\", r"\\?\Z:\", r"\\host\share\", r"\\?\UNC\host\share\"] {
            let path = Path::new(prefix).join("Tools~Preview");
            let (drive, parts) = probe_root(&path).unwrap();
            assert_eq!(drive, Path::new(prefix));
            assert_eq!(parts.as_path(), Path::new("Tools~Preview"));
        }
        assert!(probe_root(Path::new(r"Z:relative")).is_err());
        assert!(probe_root(Path::new(r"\\.\pipe\x")).is_err());
        let root = sandbox();
        let app = root.join("Tools~Preview");
        assert!(marker(&app).is_err());
        assert!(parse_rel("Tools~Preview/readme").is_err());
        fs::create_dir(&app).unwrap();
        assert!(!marker(&app).unwrap());
        assert_eq!(directory_id(&app).unwrap(), get(&app, Mode::Read).id());
        assert!(directory_id(&root.join("tools~preview")).is_err());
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
        assert!(walk_portable(&tree.join("missing")).is_err());
        fs::create_dir(&tree).unwrap();
        assert!(walk_portable(&root.join("DOCS~PREVIEW")).is_err());
        let git = tree.join("GiT");
        fs::create_dir(&git).unwrap();
        assert!(walk_portable(&tree).is_err());
        assert!(portable_id(&git.join("unseen")).is_err());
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
            assert!(walk_portable(&personal).is_err());
            assert!(walk_portable(&app.join("missing")).is_err());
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

        let marker = dir.join(CONTROL);
        fs::create_dir(&marker).unwrap();
        assert!(remove_portable(&tree, leaf).is_err());
        fs::remove_dir(marker).unwrap();
        let saved = tree.join("saved");
        fs::rename(&path, &saved).unwrap();
        fs::write(&path, b"original").unwrap();
        assert!(remove_portable(&tree, leaf).is_err());
        fs::remove_file(&path).unwrap();
        let replaced = root.join("old docs");
        fs::rename(&dir, &replaced).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::rename(saved, &path).unwrap();
        assert_eq!(portable_id(&path).unwrap(), Some(leaf.id));
        assert!(remove_portable(&tree, leaf).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        fs::remove_dir(replaced).unwrap();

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

    fn short_path(path: &Path) -> PathBuf {
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let capacity = unsafe { GetShortPathNameW(wide.as_ptr(), null_mut(), 0) };
        assert_ne!(capacity, 0);
        let mut short = vec![0; capacity as usize];
        let len = unsafe { GetShortPathNameW(wide.as_ptr(), short.as_mut_ptr(), capacity) };
        assert!(len > 0 && (len as usize) < short.len());
        PathBuf::from(OsString::from_wide(&short[..len as usize]))
    }

    #[test]
    fn control_alias_is_not_a_portable_ancestor() {
        let root = sandbox();
        let control = root.join(".ReF-SeTuP");
        let work = control.join("work");
        fs::create_dir(&control).unwrap();
        fs::create_dir(&work).unwrap();
        let short = short_path(&control);
        let alias = root.join(short.file_name().unwrap());
        for dir in [&control, &alias] {
            let app = dir.join("work");
            assert_eq!(marker(dir).unwrap_err().stage, "reserved product location");
            assert_eq!(marker(&app).unwrap_err().stage, "reserved product location");
            assert!(crate::enter_product(&app.join("unused.exe")).is_err());
        }
        fs::remove_dir(work).unwrap();
        fs::remove_dir(control).unwrap();

        for name in ["Tools~Preview", "TOOLS~1", ".ref-setup-old"] {
            let dir = root.join(name);
            fs::create_dir(&dir).unwrap();
            assert!(!marker(&dir).unwrap());
            fs::remove_dir(dir).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn short_name_never_authorizes_a_portable_write() {
        let root = sandbox();
        let path = root.join("Long directory name");
        fs::create_dir(&path).unwrap();
        let alias = short_path(&path);
        // Volumes with short-name creation disabled can return the original spelling.
        if alias != path {
            assert!(walk_portable(&alias).is_err());
            assert!(directory_id(&alias).is_err());
            let control = path.join(CONTROL);
            fs::create_dir(&control).unwrap();
            assert!(marker(&alias).unwrap());
            fs::remove_dir(control).unwrap();
        }
        fs::remove_dir(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn check_only_the_required_add_right() {
        let root = sandbox();
        let user = process_user(false).unwrap();
        for (mask, denied_dir) in [(FILE_ADD_FILE, false), (FILE_ADD_SUBDIRECTORY, true)] {
            let path = root.join("limited");
            let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
            let descriptor = descriptor(&format!("D:P(D;;0x{mask:x};;;WD)(A;;FA;;;{user})"));
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            win(unsafe { CreateDirectoryW(name.as_ptr(), &attrs) }).unwrap();
            unsafe { free_local(descriptor) }.unwrap();
            let dir = get(&path, Mode::Read);
            can_add(&dir, !denied_dir).unwrap();
            let err = can_add(&dir, denied_dir).unwrap_err();
            assert_eq!(err.code, Some(ERROR_ACCESS_DENIED as i32));
            assert!(writable(&dir).is_err());
            assert!(dir.empty().unwrap());
            drop(dir);
            fs::remove_dir(path).unwrap();
        }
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
        writable(&app).unwrap();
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
        assert_eq!(pinned.ancestor(&root), Some(app.id()));
        assert!(fs::rename(&dir, root.join("moved")).is_err());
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
        assert!(open(&target.join("PRODUCT"), Mode::Read).is_err());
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
        assert_eq!(published.ancestor(&target), Some(docs.id()));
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
    fn links_and_named_streams_are_not_managed_objects() {
        let root = sandbox();
        let path = root.join("original");
        let link = root.join("link");
        fs::write(&path, b"private").unwrap();
        fs::hard_link(&path, &link).unwrap();
        assert!(open(&link, Mode::Modify).is_err());
        assert!(walk_portable(&root).is_err());
        assert!(open(&path, Mode::Read).is_err());
        fs::remove_file(&link).unwrap();
        let ads = root.join("original:notes");
        fs::write(&ads, b"retained").unwrap();
        assert!(open(&path, Mode::Modify).is_err());
        assert!(walk_portable(&root).is_err());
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
        assert!(open(&path, Mode::Probe).is_err());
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
        let dir = get(&root, Mode::Modify);
        let err = open(&root.join(WRITER), Mode::Exclusive).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Busy);
        assert_ne!(err.stage, WRITER_BUSY);
        drop(dir);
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

        let root = sandbox();
        let control = root.join(CONTROL);
        fs::create_dir(&control).unwrap();
        let path = control.join("unins007.dat");
        fs::write(&path, b"log").unwrap();
        let id = get(&path, Mode::SlotRead).id();
        let inno = OpenOptions::new()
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
    fn rejects_other_writers_without_changing_permissions() {
        let user = process_user(false).unwrap();
        for (grant, safe) in [("GR", true), ("GW", false), ("SD", false), ("WD", false)] {
            let sddl = format!("O:{user}D:P(A;;FA;;;{user})(A;;{grant};;;WD)");
            let descriptor = descriptor(&sddl);
            let mut owner = null_mut();
            let mut dacl = null_mut();
            let mut present = 0;
            let mut defaulted = 0;
            win(unsafe { GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) })
                .unwrap();
            win(unsafe {
                GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
            })
            .unwrap();
            assert_ne!(present, 0);
            let result = unsafe { check_dacl(owner, dacl, &user, false) };
            unsafe { free_local(descriptor) }.unwrap();
            assert_eq!(result.is_ok(), safe, "{grant}");
        }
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
    fn junction_is_rejected_as_leaf_and_ancestor() {
        let root = sandbox();
        let outside = root.join("outside");
        let link = root.join("link");
        fs::create_dir(&outside).unwrap();
        fs::create_dir(&link).unwrap();
        fs::write(outside.join("sentinel"), b"untouched").unwrap();
        let handle = OpenOptions::new()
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
        assert!(open(&link, Mode::Read).is_err());
        assert!(open(&link.join("sentinel"), Mode::Modify).is_err());
        assert!(marker(&link).is_err());
        assert!(walk_portable(&root).is_err());
        assert!(walk_portable(&link.join("sentinel")).is_err());
        assert!(portable_id(&link.join("missing")).is_err());
        assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"untouched");
        fs::remove_dir(link).unwrap();
        fs::remove_file(outside.join("sentinel")).unwrap();
        fs::remove_dir(outside).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
