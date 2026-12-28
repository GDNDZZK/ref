//! Handle-based access below a trusted data directory. No lookup repairs a
//! permission, follows a shard link or overwrites a pre-existing object.
use super::Failure::{self, Busy, Damaged, Missing, Unavailable};
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) const LEASE: &str = ".attachments.lock";
pub(super) const WRITER: &str = ".attachments-write.lock";
pub(super) type Id = (u64, u64);
type Result<T> = std::result::Result<T, Failure>;

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Damaged)
}

fn lookup(e: io::Error) -> Failure {
    if e.kind() == io::ErrorKind::NotFound {
        return Missing;
    }
    #[cfg(unix)]
    if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
        return Damaged;
    }
    Unavailable
}

fn component(name: &str) -> Result<()> {
    require(
        !name.is_empty()
            && name != "."
            && name != ".."
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Data,
    Directory,
    Private,
    Sealed,
}

pub(super) struct Dir {
    pub(super) path: PathBuf,
    file: File,
    id: Id,
    parent: Option<Arc<Dir>>,
}

pub(super) struct Entry {
    dir: Arc<Dir>,
    name: String,
    file: File,
    kind: Kind,
    pub(super) id: Id,
}

pub(super) fn data_dir(path: &Path) -> Result<Arc<Dir>> {
    let path = std::path::absolute(path).map_err(|_| Unavailable)?;
    for part in path.ancestors().filter(|p| p.is_absolute()) {
        #[cfg(target_os = "macos")]
        if part == Path::new("/tmp") || part == Path::new("/var") {
            continue;
        }
        let meta = part.symlink_metadata().map_err(lookup)?;
        require(meta.is_dir() && !meta.is_symlink())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // System-owned sticky temporary directories are trusted for an
            // already-owned child. A writable non-sticky ancestor is not.
            require(meta.uid() == 0 || meta.uid() == unsafe { libc::geteuid() })?;
            require(meta.mode() & 0o022 == 0 || meta.mode() & 0o1000 != 0)?;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            require(meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)?;
        }
    }
    let file = platform::directory(None, &path).map_err(lookup)?;
    let id = platform::inspect(&file, Kind::Data)?;
    Ok(Arc::new(Dir {
        path,
        file,
        id,
        parent: None,
    }))
}

pub(super) fn open_root(data: &Arc<Dir>, create: bool) -> Result<Arc<Dir>> {
    data.child("attachments", create)
}

// The innermost directory owns both ancestors, not just their path strings.
pub(super) fn shard(root: &Arc<Dir>, first: &str, second: &str, create: bool) -> Result<Arc<Dir>> {
    require(super::hex(first, 2) && super::hex(second, 2))?;
    root.child(first, create)?.child(second, create)
}

impl Dir {
    pub(super) fn id(&self) -> Id {
        self.id
    }

    // An unlinked Unix lock file can otherwise split a live process from
    // a replacement lock at the same path. Windows denies delete sharing
    // on the open lock and all pinned directory handles.
    #[cfg(unix)]
    pub(super) fn lock_root(&self, exclusive: bool) -> Result<()> {
        let locked = if exclusive {
            self.file.try_lock()
        } else {
            self.file.try_lock_shared()
        };
        locked.map_err(|_| Unavailable)
    }

    pub(super) fn parent(&self) -> &Arc<Self> {
        self.parent.as_ref().expect("not the data directory")
    }

    fn verify(&self) -> Result<()> {
        let kind = if let Some(parent) = &self.parent {
            parent.verify()?;
            Kind::Directory
        } else {
            Kind::Data
        };
        let fresh = platform::directory(self.parent.as_deref(), &self.path).map_err(lookup)?;
        require(platform::inspect(&self.file, kind)? == self.id)?;
        require(platform::inspect(&fresh, kind)? == self.id)
    }

    pub(super) fn child(self: &Arc<Self>, name: &str, create: bool) -> Result<Arc<Self>> {
        component(name)?;
        self.verify()?;
        let path = self.path.join(name);
        let file = match platform::directory(Some(self), &path) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                match platform::mkdir(self, name) {
                    Ok(()) => self.sync()?,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(lookup(e)),
                }
                platform::directory(Some(self), &path).map_err(lookup)?
            }
            other => other.map_err(lookup)?,
        };
        let id = platform::inspect(&file, Kind::Directory)?;
        let child = Arc::new(Dir {
            path,
            file,
            id,
            parent: Some(self.clone()),
        });
        child.verify()?;
        Ok(child)
    }

    fn sync(&self) -> Result<()> {
        #[cfg(unix)]
        self.file.sync_all().map_err(|_| Unavailable)?;
        // Windows has no unprivileged directory fsync. Pin directories against
        // rename and flush the file itself before and after handle rename.
        self.verify()
    }

    pub(super) fn entries(&self) -> Result<std::fs::ReadDir> {
        self.verify()?;
        let entries = self.path.read_dir().map_err(lookup)?;
        self.verify()?;
        Ok(entries)
    }

    fn entry(self: &Arc<Self>, name: &str, kind: Kind, create: bool) -> Result<Entry> {
        component(name)?;
        self.verify()?;
        let file = platform::file(self, name, create).map_err(lookup)?;
        let id = platform::inspect(&file, kind)?;
        Ok(Entry {
            dir: self.clone(),
            name: name.into(),
            file,
            kind,
            id,
        })
    }

    pub(super) fn open(self: &Arc<Self>, name: &str) -> Result<Entry> {
        self.entry(name, Kind::Sealed, false)
    }

    pub(super) fn scratch(self: &Arc<Self>, name: &str) -> Result<Entry> {
        self.entry(name, Kind::Private, false)
            .or_else(|_| self.open(name))
    }

    pub(super) fn publish(self: &Arc<Self>, name: &str, bytes: &[u8]) -> Result<()> {
        self.stage(name, |file| file.write_all(bytes))
    }

    pub(super) fn stage(
        self: &Arc<Self>,
        name: &str,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> Result<()> {
        component(name)?;
        let temp = format!(".tmp-{}", crate::util::random_hex(32));
        let mut stage = self.entry(&temp, Kind::Private, true)?;
        let result = (|| {
            write(&mut stage.file).map_err(|_| Unavailable)?;
            let mut permissions = stage.file.metadata().map_err(|_| Unavailable)?.permissions();
            permissions.set_readonly(true);
            stage.file.set_permissions(permissions).map_err(|_| Unavailable)?;
            stage.kind = Kind::Sealed;
            stage.file.sync_all().map_err(|_| Unavailable)?;
            stage.verify()?;
            platform::publish(&stage, name)?;
            #[cfg(windows)]
            stage.file.sync_all().map_err(|_| Unavailable)?;
            self.sync()?;
            require(self.open(name)?.id == stage.id)
        })();
        if result.is_err() {
            // Only the unpublished name, and only if still ours. A durability
            // failure after rename leaves a complete orphan, never a rollback.
            let _ = stage.remove();
        }
        result
    }
}

impl Entry {
    pub(super) fn verify(&self) -> Result<()> {
        self.dir.verify()?;
        require(platform::inspect(&self.file, self.kind)? == self.id)?;
        let fresh = platform::file(&self.dir, &self.name, false).map_err(lookup)?;
        require(platform::inspect(&fresh, self.kind)? == self.id)
    }

    pub(super) fn len(&self) -> Result<u64> {
        self.file.metadata().map(|m| m.len()).map_err(|_| Unavailable)
    }

    pub(super) fn read(&self, max: u64) -> Result<Vec<u8>> {
        let len = self.len()?;
        require(len <= max)?;
        let mut bytes = Vec::with_capacity(len as usize);
        (&self.file).take(max + 1).read_to_end(&mut bytes).map_err(|_| Unavailable)?;
        require(bytes.len() as u64 == len && self.len()? == len)?;
        self.verify()?;
        Ok(bytes)
    }

    pub(super) fn remove(&self) -> Result<()> {
        self.verify()?;
        platform::remove(self)?;
        self.dir.sync()
    }
}

pub(super) fn lock(data: &Arc<Dir>, name: &str, exclusive: bool) -> Result<Entry> {
    require(matches!(name, LEASE | WRITER))?;
    let entry = match data.entry(name, Kind::Private, false) {
        Err(Missing) => match data.entry(name, Kind::Private, true) {
            Ok(created) => {
                created.file.sync_all().map_err(|_| Unavailable)?;
                data.sync()?;
                created
            }
            Err(_) => data.entry(name, Kind::Private, false)?,
        },
        result => result?,
    };
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        let locked = if exclusive {
            entry.file.try_lock()
        } else {
            entry.file.try_lock_shared()
        };
        match locked {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if exclusive && name == LEASE => return Err(Busy),
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return Err(Unavailable),
        }
    }
    entry.verify()?;
    Ok(entry)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    pub(super) fn inspect(file: &File, kind: Kind) -> Result<Id> {
        let m = file.metadata().map_err(|_| Unavailable)?;
        // SAFETY: geteuid has no preconditions.
        require(m.uid() == unsafe { libc::geteuid() })?;
        match kind {
            Kind::Data => require(m.is_dir() && m.mode() & 0o022 == 0)?,
            Kind::Directory => require(m.is_dir() && m.mode() & 0o7777 == 0o700)?,
            Kind::Private | Kind::Sealed => {
                let mode = if kind == Kind::Private { 0o600 } else { 0o400 };
                require(m.is_file() && m.nlink() == 1 && m.mode() & 0o7777 == mode)?;
            }
        }
        Ok((m.dev(), m.ino()))
    }

    fn open_at(fd: i32, name: &[u8], flags: i32) -> io::Result<File> {
        let name = CString::new(name)?;
        let flags = flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        // SAFETY: directory fd is held, name is NUL-terminated. Only a new,
        // successful descriptor is passed into File::from_raw_fd.
        let fd = unsafe { libc::openat(fd, name.as_ptr(), flags, 0o600_i32) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub(super) fn directory(parent: Option<&Dir>, path: &Path) -> io::Result<File> {
        let (fd, name) = match parent {
            None => (libc::AT_FDCWD, path.as_os_str()),
            Some(dir) => (
                dir.file.as_raw_fd(),
                path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
            ),
        };
        open_at(fd, name.as_bytes(), libc::O_DIRECTORY | libc::O_RDONLY)
    }

    pub(super) fn mkdir(dir: &Dir, name: &str) -> io::Result<()> {
        let name = CString::new(name)?;
        // SAFETY: name is a single C string relative to a pinned directory.
        if unsafe { libc::mkdirat(dir.file.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn file(dir: &Dir, name: &str, create: bool) -> io::Result<File> {
        let flags = if create {
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
        } else if matches!(name, LEASE | WRITER) {
            libc::O_RDWR
        } else {
            libc::O_RDONLY
        };
        open_at(dir.file.as_raw_fd(), name.as_bytes(), flags)
    }

    pub(super) fn publish(entry: &Entry, name: &str) -> Result<()> {
        let fd = entry.dir.file.as_raw_fd();
        let from = CString::new(entry.name.as_str()).map_err(|_| Unavailable)?;
        let to = CString::new(name).map_err(|_| Unavailable)?;
        // SAFETY: both NUL-terminated components are relative to the same
        // held directory. Never emulate no-replace with a check then rename.
        #[cfg(target_os = "linux")]
        let ok = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                fd,
                from.as_ptr(),
                fd,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            ) == 0
        };
        #[cfg(target_os = "macos")]
        let ok = unsafe {
            libc::renameatx_np(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_EXCL) == 0
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let ok = {
            let _ = (fd, from, to);
            false
        };
        ok.then_some(()).ok_or(Unavailable)
    }

    pub(super) fn remove(entry: &Entry) -> Result<()> {
        let name = CString::new(entry.name.as_str()).map_err(|_| Unavailable)?;
        // SAFETY: verified private parent and leaf, exclusive writer/GC.
        let ok = unsafe { libc::unlinkat(entry.dir.file.as_raw_fd(), name.as_ptr(), 0) == 0 };
        ok.then_some(()).ok_or(Unavailable)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::{
        GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorA, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::*;

    pub(super) fn inspect(file: &File, kind: Kind) -> Result<Id> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle and output live through the call.
        require(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0)?;
        let attr = info.dwFileAttributes;
        require(attr & FILE_ATTRIBUTE_REPARSE_POINT == 0)?;
        crate::update::check_private(file).map_err(|_| Damaged)?;
        if matches!(kind, Kind::Directory | Kind::Data) {
            require(attr & FILE_ATTRIBUTE_DIRECTORY != 0)?;
        } else {
            require(file.metadata().map_err(|_| Unavailable)?.is_file())?;
            require(info.nNumberOfLinks == 1)?;
            require((attr & FILE_ATTRIBUTE_READONLY != 0) == (kind == Kind::Sealed))?;
        }
        Ok((
            info.dwVolumeSerialNumber.into(),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }

    pub(super) fn directory(_: Option<&Dir>, path: &Path) -> io::Result<File> {
        File::options()
            .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    fn create(path: &Path, directory: bool, lock: bool) -> io::Result<Option<File>> {
        let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
        if name.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        name.push(0);
        let dacl = crate::update::user_dacl().map_err(|_| io::ErrorKind::PermissionDenied)?;
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: NUL-terminated inputs, descriptor copied on creation and
        // released once. Successful handle ownership transfers to File.
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorA(
                dacl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            ) == 0 {
                return Err(io::Error::last_os_error());
            }
            let attrs = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            let result = if directory {
                if CreateDirectoryW(name.as_ptr(), &attrs) == 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(None)
                }
            } else {
                let handle = CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE | if lock { 0 } else { DELETE },
                    FILE_SHARE_READ | FILE_SHARE_WRITE | if lock { 0 } else { FILE_SHARE_DELETE },
                    &attrs,
                    CREATE_NEW,
                    0,
                    std::ptr::null_mut(),
                );
                if handle == INVALID_HANDLE_VALUE {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(Some(File::from_raw_handle(handle)))
                }
            };
            LocalFree(descriptor);
            result
        }
    }

    pub(super) fn mkdir(dir: &Dir, name: &str) -> io::Result<()> {
        create(&dir.path.join(name), true, false).map(|_| ())
    }

    pub(super) fn file(dir: &Dir, name: &str, create_new: bool) -> io::Result<File> {
        let lock = matches!(name, LEASE | WRITER);
        let path = dir.path.join(name);
        if create_new {
            return create(&path, false, lock)?.ok_or_else(|| io::ErrorKind::InvalidInput.into());
        }
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | if lock { 0 } else { FILE_SHARE_DELETE };
        File::options()
            .read(true)
            .write(lock)
            .share_mode(share)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    pub(super) fn publish(entry: &Entry, name: &str) -> Result<()> {
        let target = entry.dir.path.join(name);
        let wide: Vec<_> = target.as_os_str().encode_wide().collect();
        let bytes = wide.len() * size_of::<u16>();
        let size = size_of::<FILE_RENAME_INFO>() + bytes;
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        // SAFETY: aligned zeroed buffer (ReplaceIfExists = FALSE), trailing
        // space for the entire UTF-16 name. Rename the actual open file.
        let ok = unsafe {
            (*info).FileNameLength = bytes.try_into().map_err(|_| Unavailable)?;
            let dest = info
                .byte_add(std::mem::offset_of!(FILE_RENAME_INFO, FileName))
                .cast::<u16>();
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dest, wide.len());
            SetFileInformationByHandle(
                entry.file.as_raw_handle(),
                FileRenameInfo,
                info.cast(),
                size.try_into().map_err(|_| Unavailable)?,
            )
        };
        require(ok != 0)
    }

    pub(super) fn remove(entry: &Entry) -> Result<()> {
        let held = File::options()
            .access_mode(GENERIC_READ | DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(entry.dir.path.join(&entry.name))
            .map_err(lookup)?;
        require(inspect(&held, entry.kind)? == entry.id)?;
        // Ignore read-only only on this verified handle, never make a path
        // writable. Older volumes without disposition-ex keep the orphan.
        let disposition = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        };
        // SAFETY: held handle and typed input live through the call.
        require(unsafe {
            SetFileInformationByHandle(
                held.as_raw_handle(),
                FileDispositionInfoEx,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
            ) != 0
        })
    }
}
