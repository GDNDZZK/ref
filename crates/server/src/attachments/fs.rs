//! Handle-based access below a trusted data directory. No lookup repairs a
//! permission, follows a shard link or overwrites a pre-existing object.
use super::Failure::{self, Busy, Damaged, Missing, Unavailable};
use sha2::{Digest, Sha256};
use std::fs::{File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(all(test, windows))]
use super::tests::depot_probe::{self as dp, Part as P, Site as S};

#[cfg(test)]
use super::gc::{Phase, at_phase};
#[cfg(test)]
use crate::update::resume::IoPoint;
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
    #[cfg(windows)]
    private_from: usize,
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
    let (ancestors, file, private_from) = platform::anchor(path, None)?;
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
    #[cfg(all(test, windows))] dp::point(P::Leaf2, S::Verify);
    let id = platform::inspect(&file, Kind::Data)?;
    Ok(Arc::new(Dir {
        path,
        file,
        id,
        parent: None,
        #[cfg(windows)]
        ancestors,
        #[cfg(windows)]
        private_from,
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
            // Never extend mixed admission past the original prefix, even at the same ID.
            let (chain, file, _) = platform::anchor(&self.path, Some(self.private_from))?;
            #[cfg(test)] dp::point(P::Chain, S::Length);
            require(chain.len() == self.ancestors.len())?;
            for (old, new) in self.ancestors.iter().zip(chain) {
                require(platform::id(old)? == {
                    let id = platform::id(&new)?;
                    #[cfg(test)] dp::at(S::Chainid);
                    id
                })?;
            }
            file
        } else {
            #[cfg(test)] dp::point(P::Child, S::Open);
            platform::directory(self.parent.as_deref(), &self.path).map_err(lookup)?
        };
        #[cfg(unix)]
        let fresh = platform::directory(self.parent.as_deref(), &self.path).map_err(lookup)?;
        #[cfg(all(test, windows))] dp::point(P::Leaf2, S::Verify);
        require(platform::inspect(&self.file, kind)? == {
            #[cfg(all(test, windows))] dp::at(S::Oldid);
            self.id
        })?;
        require(platform::inspect(&fresh, kind)? == {
            #[cfg(all(test, windows))] dp::at(S::Newid);
            self.id
        })
    }

    pub(super) fn child(self: &Arc<Self>, name: &str, create: bool) -> Result<Arc<Self>> {
        #[cfg(all(test, windows))] dp::point(P::Child, S::Component);
        component(name)?;
        self.verify()?;
        let path = self.path.join(name);
        #[cfg(all(test, windows))] dp::point(P::Child, S::Open);
        let file = match platform::directory(Some(self), &path) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                match platform::mkdir(self, name) {
                    Ok(created) => created,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        #[cfg(all(test, windows))] dp::point(P::Reopen, S::Open);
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
            #[cfg(windows)]
            private_from: 0,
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
        #[cfg(all(test, windows))] let operation = dp::snapshot();
        #[cfg(all(test, windows))] dp::at(S::Component);
        component(name)?;
        self.verify()?;
        #[cfg(all(test, windows))] dp::restore(operation);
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
        #[cfg(all(test, windows))] dp::point(P::Marker, S::Open);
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
            Issue::Before(failure) => {
                #[cfg(all(test, windows))] dp::code(dp::Code::Before);
                failure
            }
            Issue::Unknown => {
                #[cfg(all(test, windows))] dp::code(dp::Code::Unknown);
                Unavailable
            }
        })
    }

    fn stage_slot_inner(
        self: &Arc<Self>,
        name: &str,
        write: impl FnOnce(&mut File) -> io::Result<()>,
        check: impl Fn(Option<&str>) -> Result<()>,
    ) -> std::result::Result<Entry, Issue> {
        #[cfg(all(test, windows))] dp::point(P::Stage, S::Component);
        component(name)?;
        let temp = format!(".tmp-{}", crate::util::random_hex(32));
        self.verify()?;
        check(None)?;
        #[cfg(all(test, windows))] dp::point(P::Stage, S::Open);
        let mut stage = self.entry(&temp, Kind::Private, true)?;
        let mut issued = false;
        let mut published = false;
        let result = (|| {
            stage.verify()?;
            check(Some(&temp))?;
            #[cfg(all(test, windows))] dp::point(P::Stage, S::Write);
            write(&mut stage.file).map_err(|_| Unavailable)?;
            #[cfg(all(test, windows))] dp::at(S::Metadata);
            let mut permissions = stage.file.metadata().map_err(|_| Unavailable)?.permissions();
            permissions.set_readonly(true);
            #[cfg(all(test, windows))] dp::at(S::Readonly);
            stage.file.set_permissions(permissions).map_err(|_| Unavailable)?;
            stage.kind = Kind::Sealed;
            #[cfg(all(test, windows))] dp::at(S::Flush1);
            stage.file.sync_all().map_err(|_| Unavailable)?;
            platform::publish(&stage, name, || {
                stage.verify()?;
                check(Some(&temp))?;
                issued = true;
                Ok(())
            })?;
            published = true;
            #[cfg(all(test, windows))] dp::point(P::Stage, S::Flush2);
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
                #[cfg(all(test, windows))] let primary = dp::snapshot();
                // Only the original temporary object may be cleaned. Its
                // presence or absence says nothing about an issued rename.
                if !published && stage.remove(|| check(Some(&temp))).is_err() {
                    tracing::warn!("unpublished attachment stage retained");
                }
                #[cfg(all(test, windows))] dp::restore(primary);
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
        #[cfg(all(test, windows))] dp::point(P::Marker, S::Resync);
        self.file.sync_all().map_err(|_| Unavailable)?;
        self.dir.sync()?;
        self.verify()
    }

    pub(crate) fn verify(&self) -> Result<()> {
        #[cfg(test)]
        at_phase(Phase::Verify);
        self.dir.verify()?;
        require(platform::inspect(&self.file, self.kind)? == {
            #[cfg(all(test, windows))] dp::at(S::Oldid);
            self.id
        })?;
        let fresh = platform::file(&self.dir, &self.name, false).map_err(lookup)?;
        require(platform::inspect(&fresh, self.kind)? == {
            #[cfg(all(test, windows))] dp::at(S::Newid);
            self.id
        })
    }

    pub(super) fn len(&self) -> Result<u64> {
        self.file.metadata().map(|m| m.len()).map_err(|_| Unavailable)
    }

    pub(crate) fn read(&self, max: u64) -> Result<Vec<u8>> {
        #[cfg(all(test, windows))] dp::point(P::Marker, S::Length);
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
            #[cfg(windows)] dp::at(S::Read);
            Reader(&self.file, len).take(max + 1).read_to_end(&mut bytes).map_err(|_| Unavailable)?;
        }
        #[cfg(all(test, windows))] dp::at(S::Reread);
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
    #[cfg(all(test, windows))] dp::point(P::Lock, S::Component);
    require(matches!(name, LEASE | WRITER | SLOT_LOCK))?;
    let entry = match data.entry(name, Kind::Private, false) {
        Err(Missing) if exclusive || name != LEASE => match {
            #[cfg(all(test, windows))] dp::point(P::Create, S::Open);
            data.entry(name, Kind::Private, true)
        } {
            Ok(created) => {
                #[cfg(all(test, windows))] dp::point(P::Create, S::Flush);
                created.file.sync_all().map_err(|_| Unavailable)?;
                data.sync()?;
                created
            }
            Err(_failure) => {
                #[cfg(all(test, windows))] let creation = dp::snapshot();
                #[cfg(all(test, windows))] dp::point(P::Reopen, S::Open);
                let reopened = data.entry(name, Kind::Private, false);
                #[cfg(all(test, windows))]
                if matches!(reopened, Err(Missing)) {
                    dp::restore(creation);
                    dp::failure(&_failure);
                }
                reopened?
            }
        },
        result => result?,
    };
    #[cfg(all(test, windows))] dp::point(P::Lock, S::Contend);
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
    #[cfg(all(test, windows))] dp::point(P::Lock, S::Verify);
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
    use std::ffi::{CStr, OsStr, c_void};
    use std::mem::{offset_of, size_of_val};
    use std::ptr::{null, null_mut};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem as nt;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidA, ConvertStringSecurityDescriptorToSecurityDescriptorA,
        ConvertStringSidToSidA, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE};
    use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

    const DIR_ACCESS: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE | READ_CONTROL;
    const RW: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
    const ALL: u32 = RW | FILE_SHARE_DELETE;
    const INSTALLER: &CStr = c"S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
    const MUTATE: u32 = DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER
        | FILE_WRITE_ATTRIBUTES | GENERIC_ALL | GENERIC_WRITE;
    const WRITES: u32 = MUTATE | FILE_WRITE_EA | FILE_WRITE_DATA | FILE_APPEND_DATA;

    struct Descriptor(*mut c_void);

    impl Descriptor {
        fn release(self) -> Result<()> {
            let owned = std::mem::ManuallyDrop::new(self);
            // SAFETY: consume the only owner without a second free in Drop.
            require(unsafe { LocalFree(owned.0) }.is_null())
        }
    }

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
        #[cfg(test)] dp::at(S::Descriptor);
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

    enum ParentRule {
        Private,
        System(Option<String>),
    }

    fn parent_rule(
        private: bool,
        depth: usize,
        mixed_before: Option<usize>,
        privacy: anyhow::Result<crate::update::ParentPrivacy>,
    ) -> Result<ParentRule> {
        use crate::update::ParentPrivacy;

        match privacy {
            Ok(ParentPrivacy::Private) => Ok(ParentRule::Private),
            _ if private => {
                #[cfg(test)] dp::fallback(P::Chain, S::Privatechain);
                Err(Damaged)
            }
            Ok(ParentPrivacy::OtherAllow(user))
                if depth > 0 && mixed_before.is_none_or(|limit| depth < limit) =>
            {
                Ok(ParentRule::System(Some(user)))
            }
            // Keep the old system check, but no mixed candidate on any error.
            Ok(ParentPrivacy::OtherAllow(_)) | Err(_) => Ok(ParentRule::System(None)),
        }
    }

    enum ParentKind {
        System,
        Mixed,
    }

    fn system_parent(file: &File, mixed_user: Option<&str>) -> Result<()> {
        #[cfg(test)] dp::fallback(P::System, S::Ssecurity);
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
        require(code == 0)?;
        let descriptor = Descriptor(descriptor);
        let mut service = null_mut();
        #[cfg(test)] dp::at(S::Service);
        require(unsafe { ConvertStringSidToSidA(INSTALLER.as_ptr().cast(), &mut service) != 0 })?;
        let service = Descriptor(service);
        // SAFETY: both allocations stay live until the entire decision is made.
        let kind = unsafe { system_acl(owner, acl, service.0, mixed_user) }?;
        if matches!(kind, ParentKind::Mixed) {
            let service_result = service.release();
            let descriptor_result = descriptor.release();
            #[cfg(test)] dp::at(S::Mrelease);
            service_result.and(descriptor_result)?;
        }
        Ok(())
    }

    // SAFETY: entry is an ordinary allow with size bytes in a validated ACL.
    unsafe fn allow_sid(entry: *mut c_void, size: u16, exact: bool) -> Result<PSID> {
        const START: usize = offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        const HEADER: usize = offset_of!(SID, SubAuthority);
        #[cfg(test)] dp::at(if exact { S::Msid } else { S::Sacesize });
        let tail = usize::from(size).checked_sub(START + HEADER).ok_or(Damaged)?;
        let sid = unsafe { entry.byte_add(START) };
        let count = unsafe { *sid.byte_add(offset_of!(SID, SubAuthorityCount)).cast::<u8>() };
        let bytes = usize::from(count).checked_mul(size_of::<u32>()).ok_or(Damaged)?;
        require(bytes <= tail && (!exact || bytes == tail))?;
        Ok(sid)
    }

    // SAFETY: owner and ACL borrow one descriptor; service is the live installer SID.
    unsafe fn system_acl(
        owner: PSID,
        acl: *mut ACL,
        service: PSID,
        mixed_user: Option<&str>,
    ) -> Result<ParentKind> {
        let trusted = |sid: PSID| unsafe {
            IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                || EqualSid(sid, service) != 0
        };
        #[cfg(test)] dp::at(S::Sowner);
        require(!owner.is_null() && unsafe { IsValidSid(owner) } != 0 && trusted(owner))?;
        // Public traverse/read/create on a system parent does not authorize
        // replacing an existing pinned child. Reject delete and ACL mutation.
        unsafe {
            #[cfg(test)] dp::at(S::Sdacl);
            require(!acl.is_null() && IsValidAcl(acl) != 0)?;
            for i in 0..(*acl).AceCount {
                let mut ptr = null_mut();
                #[cfg(test)] dp::at(S::Sace);
                require(GetAce(acl, i.into(), &mut ptr) != 0)?;
                let header = &*ptr.cast::<ACE_HEADER>();
                if u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE
                    || u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0
                {
                    continue;
                }
                #[cfg(test)] dp::at(S::Sacetype);
                require(u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE
                    && {
                        #[cfg(test)] dp::at(S::Sacesize);
                        usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>()
                    })?;
                let ace = ptr.cast::<ACCESS_ALLOWED_ACE>();
                if (*ace).Mask & MUTATE == 0 {
                    continue;
                }
                let sid = allow_sid(ptr, header.AceSize, false)?;
                #[cfg(test)] dp::at(S::Ssid);
                require(IsValidSid(sid) != 0)?;
                if trusted(sid) {
                    continue;
                }
                #[cfg(test)] dp::at(S::Smutate);
                let user = mixed_user.ok_or(Damaged)?;
                mixed_acl(owner, acl, user, i)?;
                return Ok(ParentKind::Mixed);
            }
        }
        Ok(ParentKind::System)
    }

    // SAFETY: sid is null or points to a complete SID in the live descriptor.
    unsafe fn sid_text(sid: PSID) -> Result<String> {
        #[cfg(test)] dp::at(S::Msid);
        require(!sid.is_null() && unsafe { IsValidSid(sid) } != 0)?;
        let mut text = null_mut();
        #[cfg(test)] dp::at(S::Mconvert);
        require(unsafe { ConvertSidToStringSidA(sid, &mut text) } != 0)?;
        let copy = unsafe { CStr::from_ptr(text.cast()) }.to_owned();
        #[cfg(test)] dp::at(S::Mfree);
        require(unsafe { LocalFree(text.cast()) }.is_null())?;
        #[cfg(test)] dp::at(S::Mtext);
        copy.into_string().map_err(|_| Damaged)
    }

    // SAFETY: reuse system_acl's descriptor, not the earlier privacy snapshot.
    unsafe fn mixed_acl(owner: PSID, acl: *mut ACL, user: &str, failed: u16) -> Result<()> {
        let built_in = |sid: &str| matches!(sid, "S-1-5-18" | "S-1-5-32-544");
        let owner = unsafe { sid_text(owner) }?;
        #[cfg(test)] dp::at(S::Mowner);
        require(built_in(&owner))?;
        #[cfg(test)] dp::at(S::Mdacl);
        require(!acl.is_null() && unsafe { IsValidAcl(acl) } != 0)?;
        let mut private_rejected = false;
        let mut user_failed = false;
        let count = unsafe { (*acl).AceCount };
        for index in 0..count {
            let mut entry = null_mut();
            #[cfg(test)] dp::at(S::Mace);
            require(unsafe { GetAce(acl, index.into(), &mut entry) } != 0)?;
            let header = unsafe { &*entry.cast::<ACE_HEADER>() };
            if u32::from(header.AceType) == ACCESS_DENIED_ACE_TYPE {
                continue;
            }
            #[cfg(test)] dp::at(S::Macetype);
            require(u32::from(header.AceType) == ACCESS_ALLOWED_ACE_TYPE
                && usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>())?;
            let sid = unsafe { sid_text(allow_sid(entry, header.AceSize, true)?) }?;
            let mask = unsafe { (*entry.cast::<ACCESS_ALLOWED_ACE>()).Mask };
            let inherit_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
            let installer = sid.as_bytes() == INSTALLER.to_bytes();
            let system = built_in(&sid);
            let private = system || sid == user || (inherit_only && sid == "S-1-3-0");

            // The first private mismatch must be an effective allow, not IO.
            if !private_rejected && !private {
                #[cfg(test)] dp::at(S::Mio);
                require(!inherit_only)?;
                private_rejected = true;
            }
            if index == failed {
                let user_only = sid == user && !system && !installer;
                #[cfg(test)] dp::at(S::Muser);
                require(!inherit_only && mask & MUTATE != 0 && user_only)?;
                user_failed = true;
            }
            // Even inherited and inherit-only writers must pass the non-root policy.
            #[cfg(test)] dp::at(S::Mwriter);
            require(mask & WRITES == 0 || private || installer)?;
        }
        #[cfg(test)] dp::at(S::Mfinal);
        require(private_rejected && user_failed)
    }

    fn info(file: &File) -> Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        #[cfg(test)] dp::at(S::Info);
        // SAFETY: the handle and output live through the call.
        require(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0)?;
        #[cfg(test)] dp::at(S::Attrs);
        require(info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DEVICE
            | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) == 0)?;
        Ok(info)
    }

    pub(super) fn id(file: &File) -> Result<Id> {
        let info = info(file)?;
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        #[cfg(test)] dp::at(S::Zeroindex);
        require(index != 0 && {
            #[cfg(test)] dp::at(S::Zeroserial);
            info.dwVolumeSerialNumber != 0
        })?;
        Ok((info.dwVolumeSerialNumber.into(), index))
    }

    fn check_dir(file: &File) -> Result<()> {
        require(info(file)?.dwFileAttributes & {
            #[cfg(test)] dp::at(S::Notdir);
            FILE_ATTRIBUTE_DIRECTORY
        } != 0)?;
        let mut case = FILE_CASE_SENSITIVE_INFO::default();
        #[cfg(test)] dp::at(S::Casequery);
        // SAFETY: fixed-size buffer for this information class.
        require(unsafe {
            GetFileInformationByHandleEx(file.as_raw_handle(), FileCaseSensitiveInfo,
                (&raw mut case).cast(), size_of_val(&case) as u32) != 0
        })?;
        #[cfg(test)] dp::at(S::Caseflags);
        require(case.Flags == 0)
    }

    fn streams(file: &File, directory: bool) -> Result<()> {
        let mut buf = [0u64; 8];
        // SAFETY: aligned output for the stream header and unnamed data stream.
        let ok = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileStreamInfo,
            buf.as_mut_ptr().cast(), size_of_val(&buf) as u32) };
        if ok == 0 {
            let code = io::Error::last_os_error().raw_os_error();
            #[cfg(test)] dp::at(S::Streamerr);
            return require(directory && code == Some(ERROR_HANDLE_EOF as i32));
        }
        const MAIN: &str = "::$DATA";
        let info = unsafe { &*buf.as_ptr().cast::<FILE_STREAM_INFO>() };
        #[cfg(test)] dp::at(S::Streampresent);
        require(!directory && info.NextEntryOffset == 0 && info.StreamNameLength as usize == MAIN.len() * 2)?;
        let name = unsafe {
            let ptr = buf.as_ptr().byte_add(offset_of!(FILE_STREAM_INFO, StreamName));
            std::slice::from_raw_parts(ptr.cast::<u16>(), MAIN.len())
        };
        #[cfg(test)] dp::at(S::Streamname);
        require(name.iter().copied().eq(MAIN.encode_utf16()))
    }

    pub(super) fn inspect(file: &File, kind: Kind) -> Result<Id> {
        #[cfg(test)]
        match kind {
            Kind::Data => {} // Caller distinguishes the two leaf checks.
            Kind::Directory => dp::point(P::Directory, S::Verify),
            Kind::Private => dp::point(P::Private, S::Verify),
            Kind::Sealed => dp::point(P::Sealed, S::Verify),
        }
        crate::update::check_private(file).map_err(|_| Damaged)?;
        streams(file, matches!(kind, Kind::Directory | Kind::Data))?;
        if matches!(kind, Kind::Directory | Kind::Data) {
            check_dir(file)?;
        } else {
            let info = info(file)?;
            #[cfg(test)] dp::at(S::Notfile);
            require(file.metadata().map_err(|_| Unavailable)?.is_file())?;
            #[cfg(test)] dp::at(S::Links);
            require(info.nNumberOfLinks == 1)?;
            #[cfg(test)] dp::at(S::Readonly);
            require((info.dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0) == (kind == Kind::Sealed))?;
        }
        id(file)
    }

    fn final_name(file: &File, flags: u32) -> io::Result<String> {
        let mut buf = vec![0; 32768];
        // SAFETY: length is in UTF-16 code units.
        let n = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(),
            buf.len() as u32, flags | FILE_NAME_NORMALIZED) } as usize;
        if n == 0 || n >= buf.len() {
            #[cfg(test)] dp::name_error(n == 0, false);
            return Err(io::ErrorKind::InvalidData.into());
        }
        #[cfg(test)] dp::name_error(false, true);
        String::from_utf16(&buf[..n]).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    pub(super) fn anchor(
        path: &Path,
        mixed_before: Option<usize>,
    ) -> Result<(Vec<File>, File, usize)> {
        #[cfg(test)] dp::point(P::Root, S::Encoding);
        let text = path.to_str().ok_or(Damaged)?;
        let bytes = text.as_bytes();
        #[cfg(test)] dp::at(S::Prefix);
        require(bytes.len() > 3 && bytes[0].is_ascii_uppercase() && &bytes[1..3] == b":\\")?;
        let drive = &text[..3];
        let wide: Vec<_> = drive.encode_utf16().chain([0]).collect();
        #[cfg(test)] dp::at(S::Drive);
        require(matches!(unsafe { GetDriveTypeW(wide.as_ptr()) }, DRIVE_FIXED | DRIVE_REMOVABLE))?;
        #[cfg(test)] dp::at(S::Open);
        let mut parent = File::options().access_mode(DIR_ACCESS).share_mode(RW)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(drive).map_err(lookup)?;
        check_dir(&parent)?;
        let volume = id(&parent)?.0;
        let mut filesystem = [0; 32];
        #[cfg(test)] dp::at(S::Volume);
        require(unsafe { GetVolumeInformationByHandleW(parent.as_raw_handle(), null_mut(), 0,
            null_mut(), null_mut(), null_mut(), filesystem.as_mut_ptr(), filesystem.len() as u32) != 0 })?;
        #[cfg(test)] dp::at(S::Ntfs);
        require(filesystem[..5].iter().copied().eq("NTFS\0".encode_utf16()))?;
        #[cfg(test)] dp::at(S::Guidapi);
        let guid = final_name(&parent, VOLUME_NAME_GUID).map_err(lookup)?;
        #[cfg(test)] dp::at(S::Guidform);
        require(guid.strip_prefix(r"\\?\Volume{").and_then(|v| v.strip_suffix(r"}\"))
            .is_some_and(|v| v.len() == 36 && !v.contains('\\')))?;
        #[cfg(test)] dp::at(S::Dosapi);
        require(final_name(&parent, VOLUME_NAME_DOS).map_err(lookup)? == {
            #[cfg(test)] dp::at(S::Dosmatch);
            format!(r"\\?\{drive}")
        })?;
        let mut chain = Vec::new();
        let mut first_private = None;
        #[cfg(test)]
        let total = text[3..].split('\\').count();
        for part in text[3..].split('\\') {
            let depth = chain.len();
            #[cfg(test)] dp::point(P::Chain, S::Token);
            let privacy = crate::update::parent_privacy(&parent);
            match parent_rule(first_private.is_some(), depth, mixed_before, privacy)? {
                ParentRule::Private => {
                    first_private.get_or_insert(depth);
                }
                ParentRule::System(user) => system_parent(&parent, user.as_deref())?,
            }
            #[cfg(test)] dp::point(P::Next, S::Open);
            #[cfg(test)] dp::position(depth, total);
            let next = relative(&parent, OsStr::new(part), DIR_ACCESS, RW, nt::FILE_OPEN,
                nt::FILE_DIRECTORY_FILE, null_mut()).map_err(lookup)?;
            check_dir(&next)?;
            require(id(&next)?.0 == {
                #[cfg(test)] dp::at(S::Crossvol);
                volume
            })?;
            chain.push(parent);
            parent = next;
        }
        #[cfg(test)] dp::point(P::Leaf1, S::Verify);
        inspect(&parent, Kind::Data)?;
        let private_from = first_private.unwrap_or(chain.len());
        Ok((chain, parent, private_from))
    }

    fn relative(parent: &File, name: &OsStr, access: u32, share: u32, disposition: u32,
        kind: u32, security: *mut c_void) -> io::Result<File> {
        #[cfg(test)] dp::at(S::Encoding);
        let text = name.to_str().ok_or(io::ErrorKind::InvalidInput)?;
        let mut wide: Vec<_> = name.encode_wide().collect();
        let stem = text.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "NUL" | "AUX" | "CON" | "PRN" | "CONIN$" | "CONOUT$")
            || stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|v| v.chars().count() == 1 && "0123456789¹²³".contains(v));
        #[cfg(test)] dp::at(S::Reserved);
        if reserved || { #[cfg(test)] dp::at(S::Empty); wide.is_empty() }
            || { #[cfg(test)] dp::at(S::Long); wide.len() > 255 }
            || { #[cfg(test)] dp::at(S::Trailing); text.ends_with(['.', ' ']) }
            || { #[cfg(test)] dp::at(S::Separator); text.contains(['\\', '/', ':', '\0']) }
        {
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
        #[cfg(test)] dp::at(S::Ntopen);
        // SAFETY: parent, descriptor and counted name live through synchronous open.
        let status = unsafe { nt::NtCreateFile(&mut handle, access, &attrs, &mut io, null(),
            FILE_ATTRIBUTE_NORMAL, share, disposition, options, null(), 0) };
        match status {
            STATUS_SUCCESS => {}
            STATUS_OBJECT_NAME_NOT_FOUND => return Err(io::ErrorKind::NotFound.into()),
            STATUS_OBJECT_NAME_COLLISION => return Err(io::ErrorKind::AlreadyExists.into()),
            _ => return Err(io::ErrorKind::PermissionDenied.into()),
        }
        let file = unsafe { File::from_raw_handle(handle) };
        #[cfg(test)] dp::at(S::Parentapi);
        let root = final_name(parent, VOLUME_NAME_GUID)?;
        let expected = format!("{}\\{text}", root.trim_end_matches('\\'));
        #[cfg(test)] dp::at(S::Childapi);
        let actual = final_name(&file, VOLUME_NAME_GUID)?;
        if actual != expected {
            #[cfg(test)] dp::at(S::Mismatch);
            #[cfg(test)] dp::mismatch(&root, text, &actual);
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
        #[cfg(test)] dp::point(P::Mkdir, S::Open);
        let descriptor = private()?;
        let created = relative(&dir.file, OsStr::new(name), DIR_ACCESS, RW, nt::FILE_CREATE,
            nt::FILE_DIRECTORY_FILE, descriptor.0)?;
        #[cfg(test)] dp::point(P::Reopen, S::Open);
        let reopened = directory(Some(dir), &dir.path.join(name))?;
        let check = |file| inspect(file, Kind::Directory).map_err(|_| io::ErrorKind::PermissionDenied);
        if check(&created)? != check(&reopened)? {
            #[cfg(test)] dp::at(S::Createdid);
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
            #[cfg(test)] dp::point(P::Scan, S::Enumerate);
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
            #[cfg(test)] dp::at(S::Record);
            if info.NextEntryOffset != 0 || bytes == 0 || !bytes.is_multiple_of(2)
                || bytes > io.Information - offset
            {
                return Some(Err(Damaged));
            }
            let name = unsafe { std::slice::from_raw_parts(buf.as_ptr().byte_add(offset).cast(), bytes / 2) };
            #[cfg(test)] dp::at(S::Utf);
            match String::from_utf16(name) {
                Ok(s) if s == "." || s == ".." => continue,
                Ok(s) => return Some(Ok(s)),
                Err(_) => return Some(Err(Damaged)),
            }
        }))
    }

    pub(super) fn publish(entry: &Entry, name: &str, before: impl FnOnce() -> Result<()>) -> Result<()> {
        let wide: Vec<_> = name.encode_utf16().collect();
        #[cfg(test)] dp::point(P::Stage, S::Length);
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
        #[cfg(test)] dp::point(P::Stage, S::Rename);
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

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::update::ParentPrivacy::{OtherAllow, Private};

        const USER: &str = "S-1-5-21-11-22-33-1001";
        const SERVICE: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

        fn with_acl(sddl: &str, check: impl FnOnce(PSID, *mut ACL)) {
            let input = std::ffi::CString::new(sddl).unwrap();
            let mut descriptor = null_mut();
            let mut owner = null_mut();
            let mut acl = null_mut();
            let mut present = 0;
            let mut defaulted = 0;
            // SAFETY: the descriptor owns both outputs through the callback.
            unsafe {
                assert!(ConvertStringSecurityDescriptorToSecurityDescriptorA(
                    input.as_ptr().cast(), SDDL_REVISION_1, &mut descriptor, null_mut(),
                ) != 0);
                let descriptor = Descriptor(descriptor);
                assert!(GetSecurityDescriptorOwner(descriptor.0, &mut owner, &mut defaulted) != 0);
                assert!(GetSecurityDescriptorDacl(
                    descriptor.0, &mut present, &mut acl, &mut defaulted,
                ) != 0);
                assert!(present != 0 && !acl.is_null());
                check(owner, acl);
                assert!(descriptor.release().is_ok());
            }
        }

        fn service_sid() -> Descriptor {
            let mut service = null_mut();
            assert!(unsafe { ConvertStringSidToSidA(INSTALLER.as_ptr().cast(), &mut service) } != 0);
            Descriptor(service)
        }

        #[test]
        fn mixed_parent_requires_complete_acl() {
            let service = service_sid();
            let user = format!("(A;;FA;;;{USER})");
            for owner in ["SY", "BA"] {
                for grants in [
                    format!("{user}(A;;GR;;;WD)"),
                    format!("(A;;GR;;;WD){user}"),
                    format!("{user}(A;;GW;;;{USER})(A;;FA;;;{SERVICE})(A;OICIIO;FA;;;CO)"),
                ] {
                    let sddl = format!("O:{owner}D:P(A;;FA;;;SY){grants}");
                    with_acl(&sddl, |owner, acl| unsafe {
                        assert!(matches!(system_acl(owner, acl, service.0, None), Err(Damaged)));
                        assert!(matches!(system_acl(owner, acl, service.0, Some(USER)),
                            Ok(ParentKind::Mixed)));
                    });
                }
            }

            // Original system cases, including sibling creation, must not need mixed.
            for sddl in [
                "O:SYD:P(A;;FA;;;BA)(A;;GR;;;WD)".to_owned(),
                format!("O:{SERVICE}D:P(A;;FA;;;{SERVICE})"),
                "O:BAD:P(A;;0x6;;;WD)(A;OICIIO;FA;;;WD)".to_owned(),
            ] {
                with_acl(&sddl, |owner, acl| unsafe {
                    for candidate in [None, Some(USER)] {
                        assert!(matches!(system_acl(owner, acl, service.0, candidate),
                            Ok(ParentKind::System)));
                    }
                });
            }

            let reject = |sddl: &str| {
                with_acl(sddl, |owner, acl| unsafe {
                    assert!(matches!(system_acl(owner, acl, service.0, Some(USER)), Err(Damaged)));
                });
            };
            for owner in [USER, SERVICE, "WD"] {
                reject(&format!("O:{owner}D:P{user}(A;;GR;;;WD)"));
            }
            for other in ["S-1-5-21-11-22-33-10010", "BU",
                "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478465"] {
                reject(&format!("O:SYD:P(A;;FA;;;{other})(A;;GR;;;WD)"));
            }
            for mask in [DELETE, FILE_DELETE_CHILD, WRITE_DAC, WRITE_OWNER, FILE_WRITE_ATTRIBUTES,
                GENERIC_ALL, GENERIC_WRITE, FILE_WRITE_EA, FILE_WRITE_DATA, FILE_APPEND_DATA] {
                let grant = format!("(A;;0x{mask:x};;;BU)");
                reject(&format!("O:SYD:P(A;;GR;;;WD){user}{grant}"));
                reject(&format!("O:SYD:P(A;;GR;;;WD){grant}{user}"));
            }
            for grant in ["(A;OICIIO;GW;;;BU)", "(A;ID;GW;;;BU)", "(A;;GW;;;CO)",
                "(D;;FA;;;BU)(A;;GW;;;BU)"] {
                reject(&format!("O:SYD:P(A;;GR;;;WD){user}{grant}"));
                reject(&format!("O:SYD:P(A;;GR;;;WD){grant}{user}"));
            }

            // Neither the earlier classification nor a different failure index is proof.
            reject(&format!("O:SYD:P{user}"));
            reject(&format!("O:SYD:P{user}(A;OICIIO;GR;;;WD)"));
            reject(&format!("O:SYD:P{user}(A;OICIIO;GR;;;WD)(A;;GR;;;WD)"));
            with_acl(&format!("O:SYD:P{user}(A;;GR;;;WD)"), |owner, acl| unsafe {
                assert!(mixed_acl(owner, acl, USER, 1).is_err());
                assert!(mixed_acl(owner, acl, USER, 2).is_err());
                assert!(mixed_acl(owner, null_mut(), USER, 0).is_err());
                assert!(system_acl(owner, null_mut(), service.0, Some(USER)).is_err());
                (*acl).AclRevision = u8::MAX;
                assert!(mixed_acl(owner, acl, USER, 0).is_err());
                assert!(system_acl(owner, acl, service.0, Some(USER)).is_err());
            });
            check_malformed_allows(&service);
            assert!(service.release().is_ok());
        }

        fn check_malformed_allows(service: &Descriptor) {
            let sddl = format!("O:SYD:P(A;;GR;;;WD)(A;;FA;;;{USER})(A;OICIIO;GR;;;SY)");
            with_acl(&sddl, |owner, acl| unsafe {
                // Use only shorter declared lengths with the original full allocation.
                let mut entry = null_mut();
                assert!(GetAce(acl, 1, &mut entry) != 0);
                let size = (*entry.cast::<ACE_HEADER>()).AceSize;
                for short in 0..size {
                    assert!(allow_sid(entry, short, false).is_err());
                    assert!(allow_sid(entry, short, true).is_err());
                }
                let sid = allow_sid(entry, size, true).unwrap().cast::<SID>();
                (*sid).SubAuthorityCount -= 1;
                assert!(allow_sid(entry, size, false).is_ok());
                assert!(allow_sid(entry, size, true).is_err());
                (*sid).SubAuthorityCount += 1;

                // Malformed trailing read-only/IO entries cannot be skipped after U.
                assert!(GetAce(acl, 2, &mut entry) != 0);
                let header = entry.cast::<ACE_HEADER>();
                let sid = allow_sid(entry, (*header).AceSize, true).unwrap().cast::<SID>();
                (*sid).Revision = 0;
                assert!(system_acl(owner, acl, service.0, Some(USER)).is_err());
                (*sid).Revision = 1;
                (*header).AceType = u8::MAX;
                assert!(system_acl(owner, acl, service.0, Some(USER)).is_err());
                (*header).AceFlags = 0;
                assert!(system_acl(owner, acl, service.0, Some(USER)).is_err());
            });
        }

        #[test]
        fn mixed_parent_stops_before_private() {
            let other = || Ok(OtherAllow(USER.to_owned()));
            let error = || Err(anyhow::anyhow!("private check failed"));
            assert!(matches!(parent_rule(false, 0, None, other()), Ok(ParentRule::System(None))));
            assert!(matches!(parent_rule(false, 1, None, error()), Ok(ParentRule::System(None))));
            assert!(matches!(parent_rule(true, 2, None, error()), Err(Damaged)));
            assert!(matches!(parent_rule(true, 2, None, Ok(Private)), Ok(ParentRule::Private)));

            let service = service_sid();
            let sddl = format!("O:SYD:P(A;;FA;;;{USER})(A;;GR;;;WD)");
            with_acl(&sddl, |owner, acl| {
                let check = |depth, limit| {
                    let Ok(ParentRule::System(user)) = parent_rule(false, depth, limit, other()) else {
                        panic!("expected system check");
                    };
                    unsafe { system_acl(owner, acl, service.0, user.as_deref()) }
                };
                // Recheck the same descriptor twice against the original boundary.
                for _ in 0..2 {
                    assert!(matches!(check(1, Some(2)), Ok(ParentKind::Mixed)));
                    assert!(matches!(check(2, Some(2)), Err(Damaged)));
                    assert!(matches!(check(3, Some(2)), Err(Damaged)));
                    assert!(matches!(parent_rule(false, 1, Some(2), Ok(Private)),
                        Ok(ParentRule::Private)));
                    assert!(matches!(parent_rule(true, 2, Some(2), other()), Err(Damaged)));
                }
                assert!(matches!(check(4, Some(5)), Ok(ParentKind::Mixed)));
                assert!(matches!(check(5, Some(5)), Err(Damaged)));
                assert!(matches!(check(2, None), Ok(ParentKind::Mixed)));
            });
            assert!(service.release().is_ok());
        }
    }
}
