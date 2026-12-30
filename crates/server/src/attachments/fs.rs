//! Handle-based access below a trusted data directory. No lookup repairs a
//! permission, follows a shard link or overwrites a pre-existing object.
use super::Failure::{self, Busy, Damaged, Missing, Unavailable};
use sha2::{Digest, Sha256};
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(test)]
use super::gc::{Phase, at_phase};
#[cfg(test)]
use crate::update::resume::IoPoint;
#[cfg(all(test, windows, ref_setup_fixture))]
use crate::update::resume::scope_probe::{self as probe, Code, Part, Site};
#[cfg(test)]
type SlotProbe = Arc<dyn Fn(IoPoint) -> Result<()> + Send + Sync>;

pub(super) const LEASE: &str = ".attachments.lock";
const SLOT_LOCK: &str = "update-resume.lock";
pub(super) const WRITER: &str = ".attachments-write.lock";
pub(super) type Id = (u64, u64);
type Result<T> = std::result::Result<T, Failure>;

pub(crate) enum Issue {
    Before(Failure),
    Unknown,
}

impl From<Failure> for Issue {
    fn from(failure: Failure) -> Self {
        Self::Before(failure)
    }
}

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

pub(crate) struct Dir {
    pub(super) path: PathBuf,
    file: File,
    id: Id,
    parent: Option<Arc<Dir>>,
    #[cfg(windows)]
    ancestors: Vec<File>,
}

pub(crate) struct Entry {
    dir: Arc<Dir>,
    name: String,
    file: File,
    kind: Kind,
    pub(super) id: Id,
    #[cfg(test)]
    slot_probe: Option<SlotProbe>,
}

pub(crate) fn data_dir(path: &Path) -> Result<Arc<Dir>> {
    #[cfg(windows)]
    let (ancestors, file) = platform::anchor(path)?;
    #[cfg(windows)]
    let path = path.to_owned();
    #[cfg(unix)]
    let path = std::path::absolute(path).map_err(|_| Unavailable)?;
    #[cfg(unix)]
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
    }
    #[cfg(unix)]
    let file = platform::directory(None, &path).map_err(lookup)?;
    #[cfg(all(test, windows, ref_setup_fixture))]
    probe::enter(Part::Leaf2, ancestors.len(), Site::Token);
    let id = platform::inspect(&file, Kind::Data)?;
    Ok(Arc::new(Dir {
        path,
        file,
        id,
        parent: None,
        #[cfg(windows)]
        ancestors,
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
    // Cleanup requires local directory locking and durable namespace updates.
    pub(super) fn supports_sweep(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::fd::AsRawFd;
            let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
            // SAFETY: read only after fstatfs initializes the entire result.
            if unsafe { libc::fstatfs(self.file.as_raw_fd(), fs.as_mut_ptr()) } != 0 {
                return false;
            }
            let fs = unsafe { fs.assume_init() };
            #[cfg(target_os = "linux")]
            {
                matches!(fs.f_type, libc::EXT4_SUPER_MAGIC | libc::XFS_SUPER_MAGIC
                    | libc::BTRFS_SUPER_MAGIC | libc::TMPFS_MAGIC)
            }
            #[cfg(target_os = "macos")]
            {
                fs.f_flags & libc::MNT_LOCAL != 0
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        false
    }

    pub(crate) fn id(&self) -> Id {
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
        locked.map_err(|e| match e {
            TryLockError::WouldBlock => Busy,
            TryLockError::Error(_) => Unavailable,
        })
    }

    pub(super) fn parent(&self) -> &Arc<Self> {
        self.parent.as_ref().expect("not the data directory")
    }

    pub(crate) fn verify(&self) -> Result<()> {
        let kind = if let Some(parent) = &self.parent {
            parent.verify()?;
            Kind::Directory
        } else {
            Kind::Data
        };
        #[cfg(windows)]
        let fresh = if self.parent.is_none() {
            let (chain, file) = platform::anchor(&self.path)?;
            require(chain.len() == self.ancestors.len())?;
            for (old, new) in self.ancestors.iter().zip(chain) {
                require(platform::id(old)? == platform::id(&new)?)?;
            }
            file
        } else {
            platform::directory(self.parent.as_deref(), &self.path).map_err(lookup)?
        };
        #[cfg(unix)]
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
                    Ok(created) => created,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        platform::directory(Some(self), &path).map_err(lookup)?
                    }
                    Err(e) => return Err(lookup(e)),
                }
            }
            other => other.map_err(lookup)?,
        };
        let id = platform::inspect(&file, Kind::Directory)?;
        let child = Arc::new(Dir {
            path,
            file,
            id,
            parent: Some(self.clone()),
            #[cfg(windows)]
            ancestors: Vec::new(),
        });
        if create {
            self.sync()?;
        }
        child.verify()?;
        Ok(child)
    }

    pub(super) fn sync(&self) -> Result<()> {
        #[cfg(test)]
        at_phase(Phase::Sync);
        #[cfg(unix)]
        self.file.sync_all().map_err(|_| Unavailable)?;
        // Windows has no unprivileged directory fsync. Pin directories against
        // rename and flush the file itself before and after handle rename.
        self.verify()
    }

    pub(super) fn entries(&self) -> Result<impl Iterator<Item = Result<String>> + '_> {
        self.verify()?;
        platform::entries(self)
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
            #[cfg(test)]
            slot_probe: None,
        })
    }

    pub(super) fn open(self: &Arc<Self>, name: &str) -> Result<Entry> {
        self.entry(name, Kind::Sealed, false)
    }

    pub(super) fn scratch(self: &Arc<Self>, name: &str) -> Result<Entry> {
        self.entry(name, Kind::Private, false)
            .or_else(|_| self.open(name))
    }

    pub(crate) fn slot_lock(
        self: &Arc<Self>,
        #[cfg(test)] witness: Option<&dyn Fn(Id, &std::result::Result<(), TryLockError>, bool)>,
    ) -> Result<Entry> {
        lock_inner(self, SLOT_LOCK, true, #[cfg(test)] witness)
    }

    pub(crate) fn slot_file(self: &Arc<Self>, name: &str) -> Result<Option<Entry>> {
        component(name)?;
        self.verify()?;
        let file = match platform::file(self, name, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.verify()?;
                return Ok(None);
            }
            result => result.map_err(lookup)?,
        };
        let readonly = file.metadata().map_err(|_| Unavailable)?.permissions().readonly();
        let kind = if readonly { Kind::Sealed } else { Kind::Private };
        let id = platform::inspect(&file, kind)?;
        Ok(Some(Entry { dir: self.clone(), name: name.into(), file, kind, id,
            #[cfg(test)] slot_probe: None }))
    }

    pub(crate) fn publish_slot(
        self: &Arc<Self>,
        name: &str,
        bytes: &[u8],
        check: impl Fn() -> Result<()>,
    ) -> std::result::Result<Entry, Issue> {
        self.stage_slot_inner(name, |file| file.write_all(bytes), |_| check())
    }

    pub(crate) fn publish(
        self: &Arc<Self>,
        name: &str,
        bytes: &[u8],
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        self.stage(name, |file| file.write_all(bytes), check)
    }

    pub(super) fn stage(
        self: &Arc<Self>,
        name: &str,
        write: impl FnOnce(&mut File) -> io::Result<()>,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        self.guarded_stage(name, write, |_| check())
    }

    // Bootstrap must distinguish our own temporary component from other debris.
    pub(super) fn guarded_stage(
        self: &Arc<Self>,
        name: &str,
        write: impl FnOnce(&mut File) -> io::Result<()>,
        check: impl Fn(Option<&str>) -> Result<()>,
    ) -> Result<()> {
        self.stage_slot_inner(name, write, check).map(drop).map_err(|e| match e {
            Issue::Before(failure) => failure,
            Issue::Unknown => Unavailable,
        })
    }

    fn stage_slot_inner(
        self: &Arc<Self>,
        name: &str,
        write: impl FnOnce(&mut File) -> io::Result<()>,
        check: impl Fn(Option<&str>) -> Result<()>,
    ) -> std::result::Result<Entry, Issue> {
        component(name)?;
        let temp = format!(".tmp-{}", crate::util::random_hex(32));
        self.verify()?;
        check(None)?;
        let mut stage = self.entry(&temp, Kind::Private, true)?;
        let mut issued = false;
        let mut published = false;
        let result = (|| {
            stage.verify()?;
            check(Some(&temp))?;
            write(&mut stage.file).map_err(|_| Unavailable)?;
            let mut permissions = stage.file.metadata().map_err(|_| Unavailable)?.permissions();
            permissions.set_readonly(true);
            stage.file.set_permissions(permissions).map_err(|_| Unavailable)?;
            stage.kind = Kind::Sealed;
            stage.file.sync_all().map_err(|_| Unavailable)?;
            platform::publish(&stage, name, || {
                stage.verify()?;
                check(Some(&temp))?;
                issued = true;
                Ok(())
            })?;
            published = true;
            #[cfg(windows)]
            stage.file.sync_all().map_err(|_| Unavailable)?;
            self.sync()?;
            stage.name = name.into();
            stage.verify()?;
            check(Some(name))
        })();
        match result {
            Ok(()) => Ok(stage),
            Err(e) => {
                // Only the original temporary object may be cleaned. Its
                // presence or absence says nothing about an issued rename.
                if !published && stage.remove(|| check(Some(&temp))).is_err() {
                    tracing::warn!("unpublished attachment stage retained");
                }
                Err(if issued { Issue::Unknown } else { Issue::Before(e) })
            }
        }
    }
}

impl Entry {
    #[cfg(test)]
    pub(crate) fn test_id(&self) -> (u64, u64) { self.id }

    #[cfg(test)]
    pub(crate) fn bind_probe(&mut self, f: impl Fn(IoPoint) -> Result<()> + Send + Sync + 'static) {
        self.slot_probe = Some(Arc::new(f));
    }

    #[cfg(test)]
    fn probe(&self, point: IoPoint) -> Result<()> {
        self.slot_probe.as_ref().map_or(Ok(()), |f| f(point))
    }

    pub(crate) fn verify_bytes(&self, max: u64, digest: &[u8; 32]) -> Result<()> {
        self.verify()?;
        // A cloned file descriptor would share the original read offset.
        let fresh = self.dir.entry(&self.name, self.kind, false)?;
        require(fresh.id == self.id)?;
        require(<[u8; 32]>::from(Sha256::digest(fresh.read(max)?)) == *digest)?;
        self.verify()
    }

    pub(crate) fn claim_seen(mut self, name: &str, max: u64, digest: &[u8; 32],
        check: impl Fn() -> Result<()>, issue: impl Fn()) -> Result<Self> {
        component(name)?;
        self.verify()?;
        #[cfg(windows)]
        {
            self.file = platform::delete_handle(&self)?;
        }
        platform::publish(&self, name, || {
            self.verify_bytes(max, digest)?;
            check()?;
            self.verify()?;
            #[cfg(test)]
            self.probe(IoPoint::BeforeCall)?;
            issue();
            Ok(())
        })?;
        #[cfg(test)]
        {
            self.probe(IoPoint::ReturnedOk)?;
            self.probe(IoPoint::BeforeSync)?;
        }
        self.dir.sync()?;
        #[cfg(test)]
        self.probe(IoPoint::AfterSync)?;
        require(self.dir.slot_file(&self.name)?.is_none())?;
        self.name = name.into();
        self.verify_bytes(max, digest)?;
        Ok(self)
    }

    pub(super) fn resync(&self) -> Result<()> {
        self.verify()?;
        self.file.sync_all().map_err(|_| Unavailable)?;
        self.dir.sync()?;
        self.verify()
    }

    pub(crate) fn verify(&self) -> Result<()> {
        #[cfg(test)]
        at_phase(Phase::Verify);
        self.dir.verify()?;
        require(platform::inspect(&self.file, self.kind)? == self.id)?;
        let fresh = platform::file(&self.dir, &self.name, false).map_err(lookup)?;
        require(platform::inspect(&fresh, self.kind)? == self.id)
    }

    pub(super) fn len(&self) -> Result<u64> {
        self.file.metadata().map(|m| m.len()).map_err(|_| Unavailable)
    }

    pub(crate) fn read(&self, max: u64) -> Result<Vec<u8>> {
        let len = self.len()?;
        require(len <= max)?;
        let mut bytes = Vec::with_capacity(len as usize);
        #[cfg(not(test))]
        (&self.file).take(max + 1).read_to_end(&mut bytes).map_err(|_| Unavailable)?;
        #[cfg(test)]
        {
            struct Reader<'a>(&'a File, u64);
            impl Read for Reader<'_> {
                fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                    at_phase(Phase::Read);
                    let n = self.0.read(buf)?;
                    if self.1 > 32 && n != 0 { at_phase(Phase::ReadBlock); }
                    Ok(n)
                }
            }
            Reader(&self.file, len).take(max + 1).read_to_end(&mut bytes).map_err(|_| Unavailable)?;
        }
        require(bytes.len() as u64 == len && self.len()? == len)?;
        self.verify()?;
        Ok(bytes)
    }

    pub(crate) fn remove(self, check: impl Fn() -> Result<()>) -> Result<()> {
        self.remove_inner(|_| check())
    }

    pub(crate) fn remove_seen(self, max: u64, digest: &[u8; 32], check: impl Fn() -> Result<()>) -> Result<()> {
        self.remove_seen_marked(max, digest, check, || {})
    }

    pub(crate) fn remove_seen_marked(self, max: u64, digest: &[u8; 32],
        check: impl Fn() -> Result<()>, issue: impl Fn()) -> Result<()> {
        self.remove_inner(|entry| {
            entry.verify_bytes(max, digest)?;
            check()?;
            entry.verify()?;
            #[cfg(test)]
            entry.probe(IoPoint::BeforeCall)?;
            issue();
            Ok(())
        })
    }

    fn remove_inner(self, check: impl Fn(&Self) -> Result<()>) -> Result<()> {
        self.verify()?;
        platform::remove(&self, || check(&self))?;
        #[cfg(test)]
        let probe = self.slot_probe.clone();
        drop(self.file);
        #[cfg(test)]
        if let Some(f) = &probe {
            f(IoPoint::ReturnedOk)?;
            f(IoPoint::BeforeSync)?;
        }
        self.dir.sync()?;
        #[cfg(test)]
        if let Some(f) = &probe { f(IoPoint::AfterSync)?; }
        require(self.dir.slot_file(&self.name)?.is_none())
    }
}

pub(super) fn lock(data: &Arc<Dir>, name: &str, exclusive: bool) -> Result<Entry> {
    lock_inner(data, name, exclusive, #[cfg(test)] None)
}

fn lock_inner(
    data: &Arc<Dir>, name: &str, exclusive: bool,
    #[cfg(test)] witness: Option<&dyn Fn(Id, &std::result::Result<(), TryLockError>, bool)>,
) -> Result<Entry> {
    require(matches!(name, LEASE | WRITER | SLOT_LOCK))?;
    let entry = match data.entry(name, Kind::Private, false) {
        Err(Missing) if exclusive || name != LEASE => match data.entry(name, Kind::Private, true) {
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
        #[cfg(test)]
        let report = |last| {
            if let Some(observe) = witness { observe(entry.id, &locked, last); }
        };
        match locked {
            Ok(()) => {
                #[cfg(test)]
                report(true);
                break;
            }
            Err(TryLockError::WouldBlock) if exclusive && name == LEASE => {
                #[cfg(test)]
                report(true);
                return Err(Busy);
            }
            Err(TryLockError::WouldBlock) if Instant::now() < until => {
                #[cfg(test)]
                report(false);
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                #[cfg(test)]
                report(true);
                return Err(Unavailable);
            }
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

    struct Stream(*mut libc::DIR);

    impl Stream {
        fn ptr(&self) -> *mut libc::DIR {
            self.0
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: fdopendir transferred the descriptor to this stream.
            if unsafe { libc::closedir(self.0) } != 0 {
                tracing::warn!("directory stream close failed");
            }
        }
    }

    pub(super) fn entries(dir: &Dir) -> Result<impl Iterator<Item = Result<String>>> {
        use std::os::fd::IntoRawFd;
        let file = open_at(dir.file.as_raw_fd(), b".", libc::O_DIRECTORY | libc::O_RDONLY)
            .map_err(lookup)?;
        // SAFETY: transfer ownership only on success; no shared enumeration offset.
        let ptr = unsafe { libc::fdopendir(file.as_raw_fd()) };
        require(!ptr.is_null())?;
        let _owned = file.into_raw_fd();
        let stream = Stream(ptr);
        Ok(std::iter::from_fn(move || loop {
            // SAFETY: single cursor, copy d_name before advancing; errno is thread-local.
            let item = unsafe {
                #[cfg(target_os = "linux")]
                let errno = libc::__errno_location();
                #[cfg(target_os = "macos")]
                let errno = libc::__error();
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                let errno = std::ptr::null_mut::<i32>();
                if errno.is_null() {
                    return Some(Err(Unavailable));
                }
                *errno = 0;
                let entry = libc::readdir(stream.ptr());
                if entry.is_null() {
                    #[cfg(test)]
                    at_phase(Phase::DirEof);
                    return (*errno != 0).then_some(Err(Unavailable));
                }
                std::ffi::CStr::from_ptr((*entry).d_name.as_ptr())
            };
            if !matches!(item.to_bytes(), b"." | b"..") {
                return Some(item.to_str().map(str::to_owned).map_err(|_| Damaged));
            }
        }))
    }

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

    pub(super) fn mkdir(dir: &Dir, name: &str) -> io::Result<File> {
        let name = CString::new(name)?;
        // SAFETY: name is a single C string relative to a pinned directory.
        if unsafe { libc::mkdirat(dir.file.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(io::Error::last_os_error());
        }
        open_at(dir.file.as_raw_fd(), name.as_bytes(), libc::O_DIRECTORY | libc::O_RDONLY)
    }

    pub(super) fn file(dir: &Dir, name: &str, create: bool) -> io::Result<File> {
        let flags = if create {
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
        } else if matches!(name, LEASE | WRITER | SLOT_LOCK) {
            libc::O_RDWR
        } else {
            libc::O_RDONLY
        };
        open_at(dir.file.as_raw_fd(), name.as_bytes(), flags)
    }

    pub(super) fn publish(entry: &Entry, name: &str, before: impl FnOnce() -> Result<()>) -> Result<()> {
        let fd = entry.dir.file.as_raw_fd();
        let from = CString::new(entry.name.as_str()).map_err(|_| Unavailable)?;
        let to = CString::new(name).map_err(|_| Unavailable)?;
        before()?;
        #[cfg(test)]
        if name == "complete" { at_phase(Phase::Seal); }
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

    pub(super) fn remove(entry: &Entry, check: impl Fn() -> Result<()>) -> Result<()> {
        let name = CString::new(entry.name.as_str()).map_err(|_| Unavailable)?;
        check()?;
        #[cfg(test)]
        if entry.name.ends_with(".png") || entry.name.ends_with(".gif") || entry.name.starts_with(".tmp-") {
            at_phase(Phase::Unlink);
        }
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
    use std::ffi::{OsStr, c_void};
    use std::mem::{offset_of, size_of_val};
    use std::ptr::{null, null_mut};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem as nt;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorA, ConvertStringSidToSidA, GetSecurityInfo, SDDL_REVISION_1,
        SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

    const DIR_ACCESS: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE | READ_CONTROL;
    const RW: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
    const ALL: u32 = RW | FILE_SHARE_DELETE;

    struct Descriptor(*mut c_void);

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: only successful LocalAlloc-backed descriptors enter this type.
            if !unsafe { LocalFree(self.0) }.is_null() {
                tracing::warn!("security descriptor release failed");
            }
        }
    }

    fn private() -> io::Result<Descriptor> {
        let dacl = crate::update::user_dacl().map_err(|_| io::ErrorKind::PermissionDenied)?;
        let mut descriptor = null_mut();
        // SAFETY: NUL-terminated SDDL, owned output on success.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorA(
                dacl.as_ptr(), SDDL_REVISION_1, &mut descriptor, null_mut(),
            )
        } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Descriptor(descriptor))
    }

    fn system_parent(file: &File) -> Result<()> {
        let mut owner = null_mut();
        let mut acl = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: the descriptor owns all referenced SIDs and ACEs.
        let code = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(), SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner, null_mut(), &mut acl, null_mut(), &mut descriptor,
            )
        };
        #[cfg(all(test, ref_setup_fixture))]
        if code != 0 { probe::code(Code::Win(code)); }
        require(code == 0)?;
        let _descriptor = Descriptor(descriptor);
        let installer = c"S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
        let mut service = null_mut();
        #[cfg(all(test, ref_setup_fixture))]
        let observing = probe::site().is_some();
        let converted = unsafe { ConvertStringSidToSidA(installer.as_ptr().cast(), &mut service) != 0 };
        #[cfg(all(test, ref_setup_fixture))]
        if !converted && observing {
            probe::win(Site::Service, io::Error::last_os_error().raw_os_error());
        }
        require(converted)?;
        let service = Descriptor(service);
        let trusted = |sid: PSID| unsafe {
            !sid.is_null() && IsValidSid(sid) != 0 && (IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 || EqualSid(sid, service.0) != 0)
        };
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::SOwner);
        require(trusted(owner))?;
        // Public traverse/read/create on a system parent does not authorize
        // replacing an existing pinned child. Reject delete and ACL mutation.
        const MUTATE: u32 = DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER
            | FILE_WRITE_ATTRIBUTES | GENERIC_ALL | GENERIC_WRITE;
        unsafe {
            #[cfg(all(test, ref_setup_fixture))]
            probe::point(Site::SDacl);
            require(!acl.is_null() && IsValidAcl(acl) != 0)?;
            for i in 0..(*acl).AceCount {
                let mut ptr = null_mut();
                let fetched = GetAce(acl, i.into(), &mut ptr) != 0;
                #[cfg(all(test, ref_setup_fixture))]
                if !fetched && observing {
                    probe::win(Site::SAce, io::Error::last_os_error().raw_os_error());
                }
                require(fetched)?;
                let header = &*ptr.cast::<ACE_HEADER>();
                if u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE
                    || u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
                {
                    continue;
                }
                let allow = u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE;
                #[cfg(all(test, ref_setup_fixture))]
                probe::point(if allow { Site::SAceSize } else { Site::SAceType });
                require(allow && usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>())?;
                let ace = ptr.cast::<ACCESS_ALLOWED_ACE>();
                #[cfg(all(test, ref_setup_fixture))]
                probe::point(Site::SMutate);
                require((*ace).Mask & MUTATE == 0 || trusted((&raw mut (*ace).SidStart).cast()))?;
            }
        }
        Ok(())
    }

    fn info(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        #[cfg(all(test, ref_setup_fixture))]
        let role = probe::site();
        // SAFETY: the handle and output live through the call.
        let queried = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0;
        #[cfg(all(test, ref_setup_fixture))]
        if let Some(site) = role {
            if !queried { probe::win(site, io::Error::last_os_error().raw_os_error()); }
        }
        require(queried)?;
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(match role {
            Some(Site::IdInfo) => Site::IdAttrs,
            _ => Site::DirAttrs,
        });
        require(info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE
            | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) == 0)?;
        Ok(info)
    }

    pub(super) fn id(file: &File) -> Result<Id> {
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::IdInfo);
        let info = info(file)?;
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(if index == 0 { Site::ZeroIndex } else { Site::ZeroSerial });
        require(index != 0 && info.dwVolumeSerialNumber != 0)?;
        Ok((info.dwVolumeSerialNumber.into(), index))
    }

    fn check_dir(file: &File) -> Result<()> {
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::DirInfo);
        let attrs = info(file)?.dwFileAttributes;
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::NotDir);
        require(attrs & FILE_ATTRIBUTE_DIRECTORY != 0)?;
        let mut case = FILE_CASE_SENSITIVE_INFO::default();
        #[cfg(all(test, ref_setup_fixture))]
        let observing = probe::site().is_some();
        // SAFETY: fixed-size buffer for this information class.
        let queried = unsafe {
            GetFileInformationByHandleEx(file.as_raw_handle(), FileCaseSensitiveInfo,
                (&raw mut case).cast(), size_of_val(&case) as u32) != 0
        };
        #[cfg(all(test, ref_setup_fixture))]
        if !queried && observing {
            probe::win(Site::CaseQuery, io::Error::last_os_error().raw_os_error());
        }
        require(queried)?;
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::CaseFlags);
        require(case.Flags == 0)
    }

    fn streams(file: &File, directory: bool) -> Result<()> {
        let mut buf = [0u64; 8];
        // SAFETY: aligned output for the stream header and unnamed data stream.
        let ok = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileStreamInfo,
            buf.as_mut_ptr().cast(), size_of_val(&buf) as u32) };
        if ok == 0 {
            let code = io::Error::last_os_error().raw_os_error();
            #[cfg(all(test, ref_setup_fixture))]
            if directory && code != Some(ERROR_HANDLE_EOF as i32) {
                probe::win(Site::StreamErr, code);
            }
            return require(directory && code == Some(ERROR_HANDLE_EOF as i32));
        }
        #[cfg(all(test, ref_setup_fixture))]
        if directory { probe::point(Site::StreamPresent); }
        const MAIN: &str = "::$DATA";
        let info = unsafe { &*buf.as_ptr().cast::<FILE_STREAM_INFO>() };
        require(!directory && info.NextEntryOffset == 0 && info.StreamNameLength as usize == MAIN.len() * 2)?;
        let name = unsafe {
            let ptr = buf.as_ptr().byte_add(offset_of!(FILE_STREAM_INFO, StreamName));
            std::slice::from_raw_parts(ptr.cast::<u16>(), MAIN.len())
        };
        require(name.iter().copied().eq(MAIN.encode_utf16()))
    }

    pub(super) fn inspect(file: &File, kind: Kind) -> Result<Id> {
        crate::update::check_private(file).map_err(|_| Damaged)?;
        streams(file, matches!(kind, Kind::Directory | Kind::Data))?;
        if matches!(kind, Kind::Directory | Kind::Data) {
            check_dir(file)?;
        } else {
            let info = info(file)?;
            require(file.metadata().map_err(|_| Unavailable)?.is_file())?;
            require(info.nNumberOfLinks == 1)?;
            require((info.dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0) == (kind == Kind::Sealed))?;
        }
        id(file)
    }

    fn final_name(file: &File, flags: u32) -> io::Result<String> {
        let mut buf = vec![0; 32768];
        #[cfg(all(test, ref_setup_fixture))]
        let role = match probe::site() {
            Some(Site::GuidApi) => Some((Site::GuidApi, Site::GuidSize, Site::GuidUtf)),
            Some(Site::DosApi) => Some((Site::DosApi, Site::DosSize, Site::DosUtf)),
            Some(Site::ParentApi) => Some((Site::ParentApi, Site::ParentSize, Site::ParentUtf)),
            Some(Site::ChildApi) => Some((Site::ChildApi, Site::ChildSize, Site::ChildUtf)),
            _ => None,
        };
        // SAFETY: length is in UTF-16 code units.
        let n = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(),
            buf.len() as u32, flags | FILE_NAME_NORMALIZED) } as usize;
        #[cfg(all(test, ref_setup_fixture))]
        if let Some((api, size, utf)) = role {
            if n == 0 {
                probe::win(api, io::Error::last_os_error().raw_os_error());
            } else {
                probe::point(if n >= buf.len() { size } else { utf });
            }
        }
        if n == 0 || n >= buf.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        String::from_utf16(&buf[..n]).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    pub(super) fn anchor(path: &Path) -> Result<(Vec<File>, File)> {
        let text = path.to_str().ok_or(Damaged)?;
        let bytes = text.as_bytes();
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::Prefix);
        require(bytes.len() > 3 && bytes[0].is_ascii_uppercase() && &bytes[1..3] == b":\\")?;
        #[cfg(all(test, ref_setup_fixture))]
        let observing = probe::site().is_some();
        #[cfg(all(test, ref_setup_fixture))]
        if observing {
            probe::set_total(text[3..].split('\\').count());
            probe::enter(Part::Root, 0, Site::Drive);
        }
        let drive = &text[..3];
        let wide: Vec<_> = drive.encode_utf16().chain([0]).collect();
        require(matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, DRIVE_FIXED | DRIVE_REMOVABLE))?;
        let opened = File::options().access_mode(DIR_ACCESS).share_mode(RW)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(drive);
        #[cfg(all(test, ref_setup_fixture))]
        probe::observe(Site::Open, &opened);
        let mut parent = opened.map_err(lookup)?;
        check_dir(&parent)?;
        let volume = id(&parent)?.0;
        let mut filesystem = [0; 32];
        let queried = unsafe { GetVolumeInformationByHandleW(parent.as_raw_handle(), null_mut(), 0,
            null_mut(), null_mut(), null_mut(), filesystem.as_mut_ptr(), filesystem.len() as u32) != 0 };
        #[cfg(all(test, ref_setup_fixture))]
        if !queried && observing {
            probe::win(Site::Volume, io::Error::last_os_error().raw_os_error());
        }
        require(queried)?;
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::Ntfs);
        require(filesystem[..5].iter().copied().eq("NTFS\0".encode_utf16()))?;
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::GuidApi);
        let guid = final_name(&parent, VOLUME_NAME_GUID).map_err(lookup)?;
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::GuidForm);
        require(guid.strip_prefix(r"\\?\Volume{").and_then(|v| v.strip_suffix(r"}\"))
            .is_some_and(|v| v.len() == 36 && !v.contains('\\')))?;
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::DosApi);
        require(final_name(&parent, VOLUME_NAME_DOS).map_err(lookup)? == {
            #[cfg(all(test, ref_setup_fixture))]
            probe::point(Site::DosMatch);
            format!(r"\\?\{drive}")
        })?;
        let mut chain = Vec::new();
        let mut private = false;
        for part in text[3..].split('\\') {
            #[cfg(all(test, ref_setup_fixture))]
            probe::enter(if private { Part::Chain } else { Part::Private }, chain.len(), Site::Token);
            if crate::update::check_private(&parent).is_ok() {
                private = true;
            } else {
                require(!private)?;
                #[cfg(all(test, ref_setup_fixture))]
                probe::fallback();
                system_parent(&parent)?;
            }
            #[cfg(all(test, ref_setup_fixture))]
            probe::enter(Part::Next, chain.len() + 1, Site::Encoding);
            let next = relative(&parent, OsStr::new(part), DIR_ACCESS, RW, nt::FILE_OPEN,
                nt::FILE_DIRECTORY_FILE, null_mut()).map_err(lookup)?;
            check_dir(&next)?;
            let next_volume = id(&next)?.0;
            #[cfg(all(test, ref_setup_fixture))]
            probe::point(Site::CrossVol);
            require(next_volume == volume)?;
            chain.push(parent);
            parent = next;
        }
        #[cfg(all(test, ref_setup_fixture))]
        probe::enter(Part::Leaf1, chain.len(), Site::Token);
        inspect(&parent, Kind::Data)?;
        Ok((chain, parent))
    }

    fn relative(parent: &File, name: &OsStr, access: u32, share: u32, disposition: u32,
        kind: u32, security: *mut c_void) -> io::Result<File> {
        let text = name.to_str().ok_or(io::ErrorKind::InvalidInput)?;
        let mut wide: Vec<_> = name.encode_wide().collect();
        let stem = text.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "NUL" | "AUX" | "CON" | "PRN" | "CONIN$" | "CONOUT$")
            || stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|v| v.chars().count() == 1 && "0123456789¹²³".contains(v));
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::Reserved);
        if reserved || {
            #[cfg(all(test, ref_setup_fixture))]
            probe::point(Site::Empty);
            wide.is_empty()
        } || {
            #[cfg(all(test, ref_setup_fixture))]
            probe::point(Site::Long);
            wide.len() > 255
        } || {
            #[cfg(all(test, ref_setup_fixture))]
            probe::point(Site::Trailing);
            text.ends_with(['.', ' '])
        } || {
            #[cfg(all(test, ref_setup_fixture))]
            probe::point(Site::Separator);
            text.contains(['\\', '/', ':', '\0'])
        } {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let bytes = (wide.len() * size_of::<u16>()) as u16;
        let string = UNICODE_STRING { Length: bytes, MaximumLength: bytes, Buffer: wide.as_mut_ptr() };
        let attrs = OBJECT_ATTRIBUTES {
            Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle(), ObjectName: &string,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            SecurityDescriptor: security.cast_const().cast(), SecurityQualityOfService: null(),
        };
        let mut handle = null_mut();
        let mut io = IO_STATUS_BLOCK::default();
        let mut options = kind | nt::FILE_SYNCHRONOUS_IO_NONALERT;
        if kind != nt::FILE_DIRECTORY_FILE {
            options |= nt::FILE_OPEN_REPARSE_POINT | nt::FILE_OPEN_NO_RECALL;
        }
        // SAFETY: parent, descriptor and counted name live through synchronous open.
        let status = unsafe { nt::NtCreateFile(&mut handle, access, &attrs, &mut io, null(),
            FILE_ATTRIBUTE_NORMAL, share, disposition, options, null(), 0) };
        #[cfg(all(test, ref_setup_fixture))]
        if status != STATUS_SUCCESS {
            probe::point(Site::NtOpen);
            probe::code(Code::Nt(status as u32));
        }
        match status {
            STATUS_SUCCESS => {}
            STATUS_OBJECT_NAME_NOT_FOUND => return Err(io::ErrorKind::NotFound.into()),
            STATUS_OBJECT_NAME_COLLISION => return Err(io::ErrorKind::AlreadyExists.into()),
            _ => return Err(io::ErrorKind::PermissionDenied.into()),
        }
        let file = unsafe { File::from_raw_handle(handle) };
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::ParentApi);
        let root = final_name(parent, VOLUME_NAME_GUID)?;
        let expected = format!("{}\\{text}", root.trim_end_matches('\\'));
        #[cfg(all(test, ref_setup_fixture))]
        probe::point(Site::ChildApi);
        if final_name(&file, VOLUME_NAME_GUID)? != expected {
            #[cfg(all(test, ref_setup_fixture))]
            probe::point(Site::Mismatch);
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(file)
    }

    pub(super) fn directory(parent: Option<&Dir>, path: &Path) -> io::Result<File> {
        let parent = parent.ok_or(io::ErrorKind::InvalidInput)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        relative(&parent.file, name, DIR_ACCESS, RW, nt::FILE_OPEN, nt::FILE_DIRECTORY_FILE, null_mut())
    }

    pub(super) fn mkdir(dir: &Dir, name: &str) -> io::Result<File> {
        let descriptor = private()?;
        let created = relative(&dir.file, OsStr::new(name), DIR_ACCESS, RW, nt::FILE_CREATE,
            nt::FILE_DIRECTORY_FILE, descriptor.0)?;
        let reopened = directory(Some(dir), &dir.path.join(name))?;
        let check = |file| inspect(file, Kind::Directory).map_err(|_| io::ErrorKind::PermissionDenied);
        if check(&created)? != check(&reopened)? {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(reopened)
    }

    pub(super) fn file(dir: &Dir, name: &str, create: bool) -> io::Result<File> {
        let lock = matches!(name, LEASE | WRITER | SLOT_LOCK);
        let mut access = GENERIC_READ | SYNCHRONIZE;
        if create || lock {
            access |= GENERIC_WRITE;
        }
        if create && !lock {
            access |= DELETE;
        }
        let descriptor = create.then(private).transpose()?;
        relative(&dir.file, OsStr::new(name), access, if lock { RW } else { ALL },
            if create { nt::FILE_CREATE } else { nt::FILE_OPEN }, nt::FILE_NON_DIRECTORY_FILE,
            descriptor.as_ref().map_or(null_mut(), |d| d.0))
    }

    pub(super) fn entries(dir: &Dir) -> Result<impl Iterator<Item = Result<String>> + '_> {
        let mut restart = true;
        Ok(std::iter::from_fn(move || loop {
            let mut io = IO_STATUS_BLOCK::default();
            let mut buf = [0u64; 68];
            // SAFETY: single entry, aligned output, synchronous query on a pinned handle.
            let status = unsafe { nt::NtQueryDirectoryFile(dir.file.as_raw_handle(), null_mut(),
                None, null(), &mut io, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32,
                nt::FileNamesInformation, true, null(), restart) };
            restart = false;
            if status == STATUS_NO_MORE_FILES {
                return None;
            }
            let offset = offset_of!(nt::FILE_NAMES_INFORMATION, FileName);
            if status != STATUS_SUCCESS || !(offset..=size_of_val(&buf)).contains(&io.Information) {
                return Some(Err(Unavailable));
            }
            let info = unsafe { &*buf.as_ptr().cast::<nt::FILE_NAMES_INFORMATION>() };
            let bytes = info.FileNameLength as usize;
            if info.NextEntryOffset != 0 || bytes == 0 || !bytes.is_multiple_of(2)
                || bytes > io.Information - offset
            {
                return Some(Err(Damaged));
            }
            let name = unsafe { std::slice::from_raw_parts(buf.as_ptr().byte_add(offset).cast(), bytes / 2) };
            match String::from_utf16(name) {
                Ok(s) if s == "." || s == ".." => continue,
                Ok(s) => return Some(Ok(s)),
                Err(_) => return Some(Err(Damaged)),
            }
        }))
    }

    pub(super) fn publish(entry: &Entry, name: &str, before: impl FnOnce() -> Result<()>) -> Result<()> {
        let wide: Vec<_> = name.encode_utf16().collect();
        require(wide.len() <= 255)?;
        let bytes = wide.len() * size_of::<u16>();
        let offset = offset_of!(nt::FILE_RENAME_INFORMATION, FileName);
        let size = (offset + bytes).max(size_of::<nt::FILE_RENAME_INFORMATION>());
        let mut buffer = vec![0u64; size.div_ceil(size_of::<u64>())];
        let info = buffer.as_mut_ptr().cast::<nt::FILE_RENAME_INFORMATION>();
        let mut io = IO_STATUS_BLOCK::default();
        // SAFETY: aligned zeroed header (no replace) and checked UTF-16 tail.
        let status = unsafe {
            (*info).RootDirectory = entry.dir.file.as_raw_handle();
            (*info).FileNameLength = bytes as u32;
            let dest = buffer.as_mut_ptr().byte_add(offset).cast::<u16>();
            dest.copy_from_nonoverlapping(wide.as_ptr(), wide.len());
            before()?;
            nt::NtSetInformationFile(entry.file.as_raw_handle(), &mut io, info.cast(), size as u32,
                nt::FileRenameInformation)
        };
        require(status == STATUS_SUCCESS)
    }

    pub(super) fn delete_handle(entry: &Entry) -> Result<File> {
        let held = relative(&entry.dir.file, OsStr::new(&entry.name), GENERIC_READ | DELETE | SYNCHRONIZE | FILE_WRITE_ATTRIBUTES,
            ALL, nt::FILE_OPEN, nt::FILE_NON_DIRECTORY_FILE, null_mut()).map_err(lookup)?;
        require(inspect(&held, entry.kind)? == entry.id)?;
        Ok(held)
    }

    pub(super) fn remove(entry: &Entry, check: impl Fn() -> Result<()>) -> Result<()> {
        let held = delete_handle(entry)?;
        check()?;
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
