//! Windows per-user installation protocol. The portable path never acquires a writer.
#![cfg(windows)]

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

mod entries;
pub mod fs;
mod gui_gate;
pub mod package;
mod store;
pub mod txn;

use fs::{FileId, Mode, Node};
pub use package::PackageSpec;
pub use txn::{Decision, Outcome};

pub type R<T> = Result<T, MaintenanceError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Busy,
    Identity,
    UnsafePath,
    Conflict,
    InvalidPackage,
    Io,
    Registry,
    NeedsRecovery,
    Arguments,
    Capacity,
}

#[derive(Clone, Debug)]
pub struct MaintenanceError {
    pub kind: ErrorKind,
    pub stage: &'static str,
    pub code: Option<i32>,
    pub path: Option<String>,
    binding: Option<(Id, bool)>,
}

impl MaintenanceError {
    pub fn new(kind: ErrorKind, stage: &'static str) -> Self {
        Self {
            kind,
            stage,
            code: None,
            path: None,
            binding: None,
        }
    }

    fn bound(mut self, owner: &Identity) -> Self {
        self.binding = Some((owner.install_id, owner.created_app_dir));
        self
    }

    pub fn binding(&self) -> Option<(Id, bool)> {
        self.binding
    }

    pub fn writer_busy(&self) -> bool {
        self.kind == ErrorKind::Busy && self.stage == fs::WRITER_BUSY
    }

    fn at(mut self, path: &fs::Rel) -> Self {
        self.path = Some(path.as_str().into());
        self
    }
}

impl fmt::Display for MaintenanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Windows maintenance {:?}: {}", self.kind, self.stage)?;
        if let Some(path) = &self.path {
            write!(f, " ({path})")?;
        }
        if let Some(code) = self.code {
            write!(f, " [OS {code}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for MaintenanceError {}

impl From<io::Error> for MaintenanceError {
    fn from(error: io::Error) -> Self {
        let code = error.raw_os_error();
        let kind = match code {
            Some(32 | 33) => ErrorKind::Busy,
            Some(80 | 145 | 183) => ErrorKind::Conflict,
            Some(39 | 112 | 206) => ErrorKind::Capacity,
            _ => ErrorKind::Io,
        };
        Self {
            kind,
            stage: "file operation",
            code,
            path: None,
            binding: None,
        }
    }
}

fn identity_error() -> MaintenanceError {
    MaintenanceError::new(
        ErrorKind::Identity,
        "verify .ref-setup and uninstall registration",
    )
}

fn recovery() -> MaintenanceError {
    MaintenanceError::new(
        ErrorKind::NeedsRecovery,
        "verify installation; retry .ref-setup\\ref-maint.exe recover",
    )
}

fn ensure(ok: bool) -> R<()> {
    if ok { Ok(()) } else { Err(identity_error()) }
}

macro_rules! hex_type {
    ($name:ident, $n:expr) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $name(pub [u8; $n]);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                for byte in self.0 {
                    write!(f, "{byte:02x}")?;
                }
                Ok(())
            }
        }

        impl FromStr for $name {
            type Err = MaintenanceError;

            fn from_str(s: &str) -> R<Self> {
                ensure(s.len() == $n * 2 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))?;
                let mut bytes = [0; $n];
                for (index, out) in bytes.iter_mut().enumerate() {
                    *out = u8::from_str_radix(&s[2 * index..2 * index + 2], 16)
                        .map_err(|_| identity_error())?;
                }
                Ok(Self(bytes))
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
            }
        }
    };
}

hex_type!(Id, 16);
hex_type!(Digest, 32);

fn digest(mut file: &File) -> R<Digest> {
    file.rewind()?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(Digest(hash.finalize().into()));
        }
        hash.update(&buf[..n]);
    }
}

/// v1: magic, four LE u16 bounds (state and recovery), two NUL padded fields.
pub const fn build_stamp(version: &str, target: &str) -> [u8; 176] {
    let mut result = [0; 176];
    assert!(version.len() < 128 && target.len() < 32);
    let mut i = 0;
    while i < 16 {
        result[i] = b"REFVER01\x01\0\x01\0\x01\0\x01\0"[i];
        i += 1;
    }
    i = 0;
    while i < version.len() {
        result[16 + i] = version.as_bytes()[i];
        i += 1;
    }
    i = 0;
    while i < target.len() {
        result[144 + i] = target.as_bytes()[i];
        i += 1;
    }
    result
}

#[cfg(ref_setup_fixture)]
const APP_ID: &str = "GDNDZZK.ref.Test";
#[cfg(not(ref_setup_fixture))]
const APP_ID: &str = "GDNDZZK.ref";
const CONTROL: &str = ".ref-setup";
const MAINT: &str = "ref-maint.exe";
const LAUNCHER: &str = "bin\\ref.exe";
const TARGET: &str = if cfg!(target_arch = "aarch64") {
    "aarch64-pc-windows-msvc"
} else if cfg!(target_arch = "x86_64") {
    "x86_64-pc-windows-msvc"
} else {
    "unsupported"
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Identity {
    schema: u32,
    pub install_id: Id,
    app_id: String,
    sid: String,
    pub app: PathBuf,
    pub target: String,
    kind: String,
    initial_version: String,
    created_app_dir: bool,
    directory: FileId,
    identity_file: FileId,
    control: FileId,
    bin: FileId,
    work: FileId,
    slots: [FileId; 2],
    writer: FileId,
    run: FileId,
    entries: FileId,
    uninstaller: PathBuf,
    uninstall_id: FileId,
    uninstall_data: FileId,
    maint_sha256: Digest,
    launcher_sha256: Digest,
    maintenance_id: FileId,
    launcher_id: FileId,
}

impl Identity {
    fn control_path(&self) -> PathBuf {
        self.app.join(CONTROL)
    }

    fn check(&self, node: &Node, id: FileId, dir: bool) -> R<()> {
        ensure(node.id() == id && id.volume == self.directory.volume && node.is_dir() == dir)
    }

    fn checked(&self, name: &str, id: FileId, dir: bool, mode: Mode) -> R<Node> {
        let node = required(&self.control_path().join(name), mode)?;
        self.check(&node, id, dir)?;
        Ok(node)
    }

    fn verify(&self, key: &store::Key, uninstalling: bool) -> R<()> {
        ensure(
            self.schema == 1
                && self.app_id == APP_ID
                && self.sid == fs::user_sid()?
                && self.kind == "all"
                && self.target == TARGET
                && self.install_id.0 != [0; 16],
        )?;
        ensure(!self.initial_version.is_empty() && self.initial_version.len() < 128)?;
        check_app(&self.app)?;
        let app = required(&self.app, Mode::Read)?;
        self.check(&app, self.directory, true)?;
        self.checked("work", self.work, true, Mode::Read)?;
        let _pins = self.pin_fixed(uninstalling)?;
        key.verify(self)
    }

    fn pin_fixed(&self, uninstalling: bool) -> R<[Node; 4]> {
        let control = required(&self.control_path(), Mode::Read)?;
        self.check(&control, self.control, true)?;
        let _bin = self.checked("bin", self.bin, true, Mode::Read)?;
        let maint = self.checked(MAINT, self.maintenance_id, false, Mode::Read)?;
        let launcher = self.checked(LAUNCHER, self.launcher_id, false, Mode::Read)?;
        ensure(
            digest(maint.file())? == self.maint_sha256
                && digest(launcher.file())? == self.launcher_sha256,
        )?;
        let (exe, dat) = uninstall_files(&control, &self.uninstaller, uninstalling)?;
        self.check(&exe, self.uninstall_id, false)?;
        self.check(&dat, self.uninstall_data, false)?;
        Ok([maint, launcher, exe, dat])
    }
}

fn check_product_location(app: &Path) -> R<()> {
    use std::path::Component;

    if app.components().any(|part| match part {
        Component::Normal(name) => name
            .as_encoded_bytes()
            .eq_ignore_ascii_case(CONTROL.as_bytes()),
        Component::ParentDir => true,
        _ => false,
    }) {
        return Err(MaintenanceError::new(ErrorKind::UnsafePath, "app"));
    }
    #[cfg(ref_setup_fixture)]
    {
        let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
        ensure(
            root.is_absolute() && root.parent().is_some() && app.starts_with(root) && app != root,
        )?;
        let anchor = required(root, Mode::Read)?;
        ensure(anchor.is_dir())?;
    }
    Ok(())
}

fn check_app(app: &Path) -> R<()> {
    check_product_location(app)?;
    ensure(app.file_name() == Some("ref".as_ref()) && app.is_absolute())
}

#[test]
fn reserved_product_location() {
    #[cfg(ref_setup_fixture)]
    let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
    #[cfg(not(ref_setup_fixture))]
    let root = Path::new(r"C:\tools");
    for name in [CONTROL, r".ReF-SeTuP\work\id"] {
        let e = check_product_location(&root.join(name)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::UnsafePath);
    }
    check_product_location(&root.join(".ref-setup-old")).unwrap();
}

fn required(path: &Path, mode: Mode) -> R<Node> {
    fs::open(path, mode)?.ok_or_else(identity_error)
}

fn uninstall_files(control: &Node, exe: &Path, uninstalling: bool) -> R<(Node, Node)> {
    ensure(exe.parent() == Some(control.path()) && exe.extension() == Some("exe".as_ref()))?;
    let exe_node = required(exe, Mode::Read)?;
    // The uninstaller already owns an exclusive data handle when it invokes check.
    let log = exe.with_extension("dat");
    let data = match required(&log, Mode::SlotRead) {
        Err(e) if uninstalling && e.kind == ErrorKind::Busy => required(&log, Mode::InnoData)?,
        other => other?,
    };
    // Inno's tail deletes the derived message file even in an unsigned build that
    // never created it. Do not authorize that tail with an unknown file present.
    ensure(fs::open(&exe.with_extension("msg"), Mode::Read)?.is_none())?;
    ensure(!exe_node.is_dir() && !data.is_dir())?;
    Ok((exe_node, data))
}

#[derive(Clone, Debug)]
pub enum Scope {
    Portable,
    Managed(Identity),
    Blocked(MaintenanceError),
}

fn identity(app: &Path) -> R<Identity> {
    read_identity(app, false)
}

fn read_identity(app: &Path, uninstalling: bool) -> R<Identity> {
    check_app(app)?;
    let key = store::Key::existing(false)?;
    let node = required(&app.join(CONTROL).join("identity.json"), Mode::Read)?;
    ensure(!node.is_dir() && node.file().metadata()?.len() <= 32768)?;
    let mut bytes = Vec::new();
    node.file().take(32769).read_to_end(&mut bytes)?;
    let owner: Identity = serde_json::from_slice(&bytes).map_err(|_| identity_error())?;
    owner.check(&node, owner.identity_file, false)?;
    ensure(
        owner.app.as_os_str() == app.as_os_str()
            && serde_json::to_vec(&owner).ok().as_ref() == Some(&bytes),
    )?;
    key.anchors(owner.install_id, Digest(Sha256::digest(&bytes).into()))?;
    owner.verify(&key, uninstalling)?;
    Ok(owner)
}

fn read_launch_identity(app: &Path) -> R<Identity> {
    check_app(app)?;
    let node = required(&app.join(CONTROL).join("identity.json"), Mode::Read)?;
    ensure(!node.is_dir() && node.file().metadata()?.len() <= 32768)?;
    let mut bytes = Vec::new();
    node.file().take(32769).read_to_end(&mut bytes)?;
    let owner: Identity = serde_json::from_slice(&bytes).map_err(|_| identity_error())?;
    owner.check(&node, owner.identity_file, false)?;
    ensure(
        owner.schema == 1
            && owner.app_id == APP_ID
            && owner.sid == fs::process_sid()?
            && owner.kind == "all"
            && owner.target == TARGET
            && owner.install_id.0 != [0; 16]
            && !owner.initial_version.is_empty()
            && owner.initial_version.len() < 128
            && owner.app.as_os_str().eq_ignore_ascii_case(app.as_os_str()),
    )?;
    Ok(owner)
}

pub fn classify(app: &Path, target: &str) -> Scope {
    fn detect(app: &Path, target: &str) -> R<Scope> {
        check_product_location(app)?;
        if !fs::marker(app)? {
            return Ok(Scope::Portable);
        }
        let owner = read_launch_identity(app)?;
        ensure(target == owner.target)?;
        store::guard(&owner)?;
        Ok(Scope::Managed(owner))
    }
    detect(app, target).unwrap_or_else(Scope::Blocked)
}

fn portable_snapshot(path: &Path) -> R<Vec<fs::PortableItem>> {
    check_product_location(path)?;
    fs::exclude_portable(path, store::registered_app()?.as_deref())?;
    fs::walk_portable(path)
}

/// Only a verified missing final component is an empty destination.
pub fn check_portable_slot(path: &Path) -> R<bool> {
    Ok(!portable_snapshot(path)?.is_empty())
}

pub fn check_portable_tree(path: &Path) -> R<()> {
    if !check_portable_slot(path)? {
        return Err(MaintenanceError::new(
            ErrorKind::Conflict,
            "missing portable tree",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub enum PortableScratch {
    Staging,
    Extracted,
    Backup,
}

pub fn clear_portable_scratch(app: &Path, area: PortableScratch) -> R<()> {
    match classify(app, TARGET) {
        Scope::Portable => {}
        Scope::Managed(_) => return Err(identity_error()),
        Scope::Blocked(error) => return Err(error),
    }
    let staging = app.join(".ref-update-staging");
    let root = match area {
        PortableScratch::Staging => staging,
        PortableScratch::Extracted => staging.join("extracted"),
        PortableScratch::Backup => app.join(".ref-backup"),
    };
    let snapshot = portable_snapshot(&root)?;
    if snapshot.first().is_some_and(|item| !item.dir) {
        return Err(MaintenanceError::new(
            ErrorKind::Conflict,
            "expected portable scratch directory",
        ));
    }
    for item in snapshot.iter().rev() {
        fs::exclude_portable(&root, store::registered_app()?.as_deref())?;
        fs::remove_portable(&root, item)?;
    }
    ensure(fs::portable_id(&root)?.is_none())
}

pub struct RunGuard {
    _lock: Node,
    owner: Identity,
}

impl RunGuard {
    pub fn owner(&self) -> &Identity {
        &self.owner
    }
}

fn empty_lock(file: &File) -> R<()> {
    let metadata = file.metadata()?;
    ensure(metadata.is_file() && metadata.len() == 0)
}

pub fn enter_product(exe: &Path) -> io::Result<Option<RunGuard>> {
    let app = exe
        .parent()
        .ok_or_else(|| io::Error::other(identity_error()))?;
    match classify(app, TARGET) {
        Scope::Portable => Ok(None),
        Scope::Blocked(e) => Err(io::Error::other(e)),
        Scope::Managed(owner) => {
            let guard = owner
                .checked("run.lock", owner.run, false, Mode::RunRead)
                .map_err(io::Error::other)?;
            empty_lock(guard.file()).map_err(io::Error::other)?;
            Ok(Some(RunGuard {
                _lock: guard,
                owner,
            }))
        }
    }
}

enum Writer {
    Original(Node),
    Inherited(File),
}

/// Pins the trusted roots and the writer object for the lifetime of a transaction.
pub struct Locked {
    owner: Identity,
    app: Node,
    control: Node,
    work: Node,
    writer: Writer,
    run: Option<Node>,
    uninstalling: bool,
    poisoned: std::sync::atomic::AtomicBool,
}

impl Locked {
    pub fn writer(&self) -> &File {
        match &self.writer {
            Writer::Original(node) => node.file(),
            Writer::Inherited(file) => file,
        }
    }

    pub fn owner(&self) -> &Identity {
        &self.owner
    }

    pub fn exclusive_run(&mut self) -> R<()> {
        if self.run.is_none() {
            self.run =
                Some(
                    self.owner
                        .checked("run.lock", self.owner.run, false, Mode::Exclusive)?,
                );
        }
        self.recheck()
    }

    fn recheck(&self) -> R<()> {
        if self.poisoned.load(std::sync::atomic::Ordering::Acquire) {
            return Err(recovery());
        }
        empty_lock(self.writer())?;
        if let Some(run) = &self.run {
            empty_lock(run.file())?;
        }
        ensure(read_identity(&self.owner.app, self.uninstalling)? == self.owner)?;
        for reserved in [".ref-backup", ".ref-update-staging"] {
            if fs::open(&self.owner.app.join(reserved), Mode::Read)?.is_some() {
                return Err(MaintenanceError::new(ErrorKind::Conflict, reserved));
            }
        }
        Ok(())
    }
}

fn acquire(owner: &Identity, inherited: Option<File>, uninstalling: bool) -> R<Locked> {
    ensure(read_identity(&owner.app, uninstalling)? == *owner)?;
    let app = required(&owner.app, Mode::Read)?;
    let control = required(&owner.control_path(), Mode::Read)?;
    owner.check(&app, owner.directory, true)?;
    owner.check(&control, owner.control, true)?;
    let work = owner.checked("work", owner.work, true, Mode::Read)?;
    let writer = match inherited {
        Some(file) => {
            fs::check_writer(
                &file,
                &owner.control_path().join("writer.lock"),
                owner.writer,
            )?;
            Writer::Inherited(file)
        }
        None => {
            Writer::Original(owner.checked("writer.lock", owner.writer, false, Mode::Exclusive)?)
        }
    };
    let root = Locked {
        owner: owner.clone(),
        app,
        control,
        work,
        writer,
        run: None,
        uninstalling,
        poisoned: std::sync::atomic::AtomicBool::new(false),
    };
    root.recheck()?;
    Ok(root)
}

pub fn lock(owner: &Identity, exclusive_run: bool) -> R<Locked> {
    let mut root = acquire(owner, None, false)?;
    if exclusive_run {
        root.exclusive_run()?;
    }
    Ok(root)
}

pub fn adopt(tx: Id, writer: File) -> R<Locked> {
    let exe = std::env::current_exe()?;
    let app = exe.ancestors().nth(4).ok_or_else(identity_error)?;
    ensure(
        exe == app
            .join(CONTROL)
            .join("work")
            .join(tx.to_string())
            .join("updater.exe"),
    )?;
    let root = acquire(&identity(app)?, Some(writer), false)?;
    txn::verify_helper(&root, tx)?;
    Ok(root)
}

fn field(stage: &'static str) -> impl FnOnce(MaintenanceError) -> MaintenanceError {
    move |mut e| {
        e.stage = stage;
        e
    }
}

fn forbidden_location(path: &Path) -> R<bool> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Downloads, FOLDERID_Windows, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
    };
    let upper = |p: &Path| -> R<PathBuf> {
        let text = p.to_str().ok_or_else(identity_error)?;
        Ok(PathBuf::from(
            text.trim_start_matches(r"\\?\")
                .replace('/', "\\")
                .to_uppercase(),
        ))
    };
    let path = upper(path)?;
    if path.starts_with(upper(&std::env::temp_dir())?) {
        return Ok(true);
    }
    for folder in [FOLDERID_Downloads, FOLDERID_Windows] {
        let mut ptr = std::ptr::null_mut();
        // Only compare the configured exclusion; Downloads may be absent or redirected.
        // Actual target and ancestor permissions are checked separately through fs::open.
        let hr = unsafe {
            SHGetKnownFolderPath(
                &folder,
                KF_FLAG_DONT_VERIFY as u32,
                std::ptr::null_mut(),
                &mut ptr,
            )
        };
        if hr < 0 || ptr.is_null() {
            return Err(identity_error());
        }
        // Shell returns a NUL-terminated string in a task allocation.
        let result = unsafe {
            let mut len = 0;
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let value = String::from_utf16(std::slice::from_raw_parts(ptr, len));
            CoTaskMemFree(ptr.cast());
            value
        };
        if path.starts_with(upper(Path::new(&result.map_err(|_| identity_error())?))?) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn probe_target(path: &Path) -> R<bool> {
    match fs::open(path, Mode::Read)? {
        None => Ok(true),
        Some(dir) if dir.is_dir() && dir.empty()? => Ok(false),
        _ => Err(MaintenanceError::new(ErrorKind::Conflict, "app")),
    }
}

/// The only operation allowed to create shared ancestors. It never creates either target.
pub fn preflight(app: &Path, portable: bool, create_root: bool) -> R<bool> {
    fs::user_sid()?;
    if store::Key::open(false)?.is_some() {
        return Err(identity_error());
    }
    check_app(app).map_err(field("app"))?;
    let root = app.parent().ok_or_else(identity_error)?;
    let end = root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(identity_error)?;
    if end.eq_ignore_ascii_case("ref")
        || end.eq_ignore_ascii_case("git")
        || forbidden_location(root)?
    {
        return Err(MaintenanceError::new(ErrorKind::UnsafePath, "root"));
    }
    if root
        .to_str()
        .ok_or_else(identity_error)?
        .encode_utf16()
        .count()
        > 200
    {
        return Err(MaintenanceError::new(ErrorKind::Capacity, "root"));
    }
    let created = probe_target(app).map_err(field("app"))?;
    if portable {
        probe_target(&root.join("git")).map_err(field("portable"))?;
    }
    let mut pending = Vec::new();
    let mut parent_path = root;
    let mut parent = loop {
        if let Some(p) = fs::open(parent_path, Mode::Read).map_err(field("root"))? {
            break p;
        }
        pending.push(
            parent_path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(identity_error)?,
        );
        parent_path = parent_path.parent().ok_or_else(identity_error)?;
    };
    if fs::free_space(&parent)? < 2 * store::SLOT_BYTES as u64 + entries::RECEIPT_BYTES {
        return Err(MaintenanceError::new(ErrorKind::Capacity, "root"));
    }
    if create_root {
        for name in pending.into_iter().rev() {
            let id = fs::create(&parent, name, true).map_err(field("root"))?.id();
            let next = required(&parent.path().join(name), Mode::Read)?;
            ensure(next.id() == id && next.is_dir())?;
            parent = next;
        }
        ensure(probe_target(app).map_err(field("app"))? == created)?;
    }
    Ok(created)
}
