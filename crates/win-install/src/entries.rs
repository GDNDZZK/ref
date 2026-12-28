//! Setup owns the PATH write. This ledger only records its explicit acknowledgement.

use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::fs::{self, FileId, Mode, Node};
use crate::{Digest, ErrorKind, Id, Locked, MaintenanceError, R};

const RECEIPT: &str = "entries.json";
const SCHEMA: u32 = 1;
const MAX_RECEIPT: u64 = 64 * 1024;
const MAX_LINK: u64 = 1024 * 1024;
const MENU_DIR: &str = "ref";
const GUI: &str = "ref-gui.exe";

pub(crate) enum EntryAction {
    Plan(EntryFlags),
    Commit(bool),
    Shortcuts { desktop: bool, menu: bool },
    Read,
    Remove,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryFlags {
    pub(crate) added: bool,
    pub(crate) existed: bool,
    pub(crate) sep: bool,
}

impl EntryFlags {
    fn valid(self) -> bool {
        self.added || self == Self::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Kind {
    Desktop,
    Menu,
    Folder,
}

impl Kind {
    fn field(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Menu | Self::Folder => "menu",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Desktop | Self::Menu => "ref.lnk",
            Self::Folder => "Open ref folder.lnk",
        }
    }

    fn target(self, app: &Path) -> PathBuf {
        match self {
            Self::Desktop | Self::Menu => app.join(GUI),
            Self::Folder => app.to_owned(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Shortcut {
    kind: Kind,
    path: PathBuf,
    parent: FileId,
    target: PathBuf,
    id: FileId,
    sha256: Digest,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MenuDir {
    path: PathBuf,
    parent: FileId,
    id: FileId,
    created: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    desktop: bool,
    menu: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct EntryReceipt {
    pub(crate) confirmed: EntryFlags,
    pub(crate) intent: Option<EntryFlags>,
    // An acknowledged zero increment is final too.
    committed: bool,
    selection: Option<Selection>,
    menu_dir: Option<MenuDir>,
    pub(crate) shortcuts: Vec<Shortcut>,
    pub(crate) sealed: bool,
    #[serde(skip)]
    pub(crate) kept: u32,
}

fn invalid() -> MaintenanceError {
    MaintenanceError::new(ErrorKind::NeedsRecovery, "state")
}

fn conflict() -> MaintenanceError {
    MaintenanceError::new(ErrorKind::Conflict, "path")
}

fn retry(same: bool) -> R<()> {
    if same { Ok(()) } else { Err(conflict()) }
}

fn at(field: &'static str) -> impl FnOnce(MaintenanceError) -> MaintenanceError {
    move |mut error| {
        error.stage = field;
        error
    }
}

impl EntryReceipt {
    fn find(&self, kind: Kind) -> Option<&Shortcut> {
        self.shortcuts.iter().find(|link| link.kind == kind)
    }

    pub(crate) fn desktop(&self) -> bool {
        self.find(Kind::Desktop).is_some()
    }

    pub(crate) fn menu(&self) -> bool {
        self.find(Kind::Menu).is_some() && self.find(Kind::Folder).is_some()
    }

    fn plan(&mut self, flags: EntryFlags) -> R<()> {
        if !flags.valid() {
            return Err(MaintenanceError::new(ErrorKind::Arguments, "path"));
        }
        if self.committed {
            return retry(self.confirmed == flags);
        }
        if self.intent.is_some_and(|previous| previous != flags) {
            return Err(conflict());
        }
        self.intent = Some(flags);
        Ok(())
    }

    fn commit(&mut self, added: bool) -> R<()> {
        if self.committed {
            return retry(self.confirmed.added == added);
        }
        let flags = self.intent.ok_or_else(conflict)?;
        if added && !flags.added {
            return Err(conflict());
        }
        self.confirmed = if added { flags } else { EntryFlags::default() };
        self.intent = None;
        self.committed = true;
        Ok(())
    }

    fn select(&mut self, selection: Selection) -> R<()> {
        if !self.committed || self.selection.is_some_and(|original| original != selection) {
            return Err(conflict());
        }
        self.selection = Some(selection);
        Ok(())
    }

    fn validate(&self, app: &Path) -> R<()> {
        if !self.confirmed.valid() || self.intent.is_some_and(|flags| !flags.valid()) {
            return Err(invalid());
        }
        if self.committed && self.intent.is_some() {
            return Err(invalid());
        }
        if !self.committed && (self.confirmed.added || self.selection.is_some()) {
            return Err(invalid());
        }
        let Some(selected) = self.selection else {
            if self.sealed || !self.shortcuts.is_empty() || self.menu_dir.is_some() {
                return Err(invalid());
            }
            return Ok(());
        };

        if let Some(dir) = &self.menu_dir {
            let ready = selected.menu && selected.desktop == self.desktop();
            let named = dir.path.is_absolute() && dir.path.file_name() == Some(MENU_DIR.as_ref());
            if !ready || !named || dir.id.volume != dir.parent.volume {
                return Err(invalid());
            }
        }
        let expected = [Kind::Desktop, Kind::Menu, Kind::Folder]
            .into_iter()
            .filter(|kind| match kind {
                Kind::Desktop => selected.desktop,
                Kind::Menu | Kind::Folder => selected.menu,
            });
        let mut actual = self.shortcuts.iter();
        for kind in expected {
            let Some(link) = actual.next() else {
                if self.sealed {
                    return Err(invalid());
                }
                break;
            };
            if link.kind != kind || link.target.as_os_str() != kind.target(app).as_os_str() {
                return Err(invalid());
            }
            let named =
                link.path.is_absolute() && link.path.file_name() == Some(kind.name().as_ref());
            if !named || link.parent.volume != link.id.volume {
                return Err(invalid());
            }
            if kind != Kind::Desktop {
                let dir = self.menu_dir.as_ref().ok_or_else(invalid)?;
                let expected = dir.path.join(kind.name());
                if link.parent != dir.id || link.path.as_os_str() != expected.as_os_str() {
                    return Err(invalid());
                }
            }
        }
        if actual.next().is_some() {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    schema: u32,
    install_id: Id,
    receipt: EntryReceipt,
    sha256: Digest,
}

impl Envelope {
    fn encode(&mut self) -> R<Vec<u8>> {
        let body = serde_json::to_vec(&(self.schema, self.install_id, &self.receipt))
            .map_err(|_| invalid())?;
        self.sha256 = Digest(Sha256::digest(body).into());
        let bytes = serde_json::to_vec(self).map_err(|_| invalid())?;
        if bytes.len() as u64 > MAX_RECEIPT {
            return Err(MaintenanceError::new(ErrorKind::Capacity, "state"));
        }
        Ok(bytes)
    }

    fn decode(bytes: &[u8], install: Id, app: &Path) -> R<Self> {
        let mut record: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if record.schema != SCHEMA || record.install_id != install || record.encode()? != bytes {
            return Err(invalid());
        }
        record.receipt.validate(app)?;
        Ok(record)
    }

    fn persist(&mut self, mut file: &File) -> R<()> {
        let previous = self.sha256;
        let bytes = self.encode()?;
        if previous != self.sha256 {
            file.rewind()?;
            file.write_all(&bytes)?;
            file.set_len(bytes.len() as u64)?;
        }
        // A retry after an uncertain acknowledgement must still cross the barrier.
        file.sync_all()?;
        if read_bytes(file)? != bytes {
            return Err(invalid());
        }
        Ok(())
    }
}

fn read_bytes(mut file: &File) -> R<Vec<u8>> {
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECEIPT {
        return Err(invalid());
    }
    Ok(bytes)
}

pub(crate) fn initialize(control: &Node, install: Id) -> R<FileId> {
    let node = fs::create(control, RECEIPT, false).map_err(at("state"))?;
    let mut record = Envelope {
        schema: SCHEMA,
        install_id: install,
        receipt: EntryReceipt::default(),
        sha256: Digest([0; 32]),
    };
    record.persist(node.file()).map_err(at("state"))?;
    Ok(node.id())
}

fn load(root: &Locked, mode: Mode) -> R<(Node, Envelope)> {
    let owner = root.owner();
    let node = owner.checked(RECEIPT, owner.entries, false, mode)?;
    let record = Envelope::decode(&read_bytes(node.file())?, owner.install_id, &owner.app)?;
    Ok((node, record))
}

pub(crate) fn finish(root: &Locked) -> R<()> {
    let (node, record) = load(root, Mode::Modify).map_err(at("state"))?;
    if record.receipt.intent.is_some() {
        return Err(invalid());
    }
    fs::remove(node).map_err(at("state"))
}

pub(crate) fn entries(root: &Locked, action: EntryAction) -> R<EntryReceipt> {
    let mode = match action {
        EntryAction::Read | EntryAction::Remove => Mode::Read,
        _ => Mode::SlotWrite,
    };
    let (node, mut record) = load(root, mode).map_err(at("state"))?;
    let file = node.file();
    match action {
        EntryAction::Read => return Ok(record.receipt),
        EntryAction::Plan(flags) => record.receipt.plan(flags)?,
        EntryAction::Commit(added) => record.receipt.commit(added)?,
        EntryAction::Shortcuts { desktop, menu } => {
            record.install_links(root, file, Selection { desktop, menu })?;
            return Ok(record.receipt);
        }
        EntryAction::Remove => {
            record.receipt.kept = record.receipt.remove_links()?;
            return Ok(record.receipt);
        }
    }
    record.persist(file).map_err(at("state"))?;
    Ok(record.receipt)
}

fn directory(path: &Path) -> R<Node> {
    let dir = fs::open(path, Mode::Read)?.ok_or_else(conflict)?;
    if !dir.is_dir() {
        return Err(conflict());
    }
    Ok(dir)
}

impl Envelope {
    fn install_links(&mut self, root: &Locked, file: &File, selected: Selection) -> R<()> {
        self.receipt.select(selected)?;
        if !self.receipt.sealed {
            self.persist(file).map_err(at("state"))?;
        }
        // Keep all three objects pinned through the final group acknowledgement.
        let mut pins = Vec::new();
        let app = &root.owner().app;
        if selected.desktop {
            let desktop = shell::folder(Kind::Desktop)
                .and_then(|path| directory(&path))
                .map_err(at("desktop"))?;
            let node = self
                .publish(file, app, &desktop, Kind::Desktop)
                .map_err(at("desktop"))?;
            pins.push(node);
        }
        if selected.menu {
            let menu = self.menu_dir(file).map_err(at("menu"))?;
            for kind in [Kind::Menu, Kind::Folder] {
                let node = self.publish(file, app, &menu, kind).map_err(at("menu"))?;
                pins.push(node);
            }
        }
        self.receipt.sealed = true;
        self.persist(file).map_err(at("state"))
    }

    fn menu_dir(&mut self, file: &File) -> R<Node> {
        let programs = directory(&shell::folder(Kind::Menu)?)?;
        let path = programs.path().join(MENU_DIR);
        if let Some(dir) = &self.receipt.menu_dir {
            if dir.path.as_os_str() != path.as_os_str() || dir.parent != programs.id() {
                return Err(conflict());
            }
            let node = directory(&path)?;
            if node.id() != dir.id {
                return Err(conflict());
            }
            return Ok(node);
        }

        let (node, created) = match fs::open(&path, Mode::Read)? {
            Some(node) if node.is_dir() => (node, false),
            Some(_) => return Err(conflict()),
            None => (fs::create(&programs, MENU_DIR, true)?, true),
        };
        let id = node.id();
        self.receipt.menu_dir = Some(MenuDir {
            path: path.clone(),
            parent: programs.id(),
            id,
            created,
        });
        self.persist(file)?;
        if !created {
            return Ok(node);
        }
        // Creation holds an exclusive handle; child operations need a pinned read handle.
        drop(node);
        let dir = directory(&path)?;
        if dir.id() != id {
            return Err(conflict());
        }
        Ok(dir)
    }

    fn publish(&mut self, file: &File, app: &Path, parent: &Node, kind: Kind) -> R<Node> {
        let path = parent.path().join(kind.name());
        if let Some(record) = self.receipt.find(kind) {
            let node = fs::open(&path, Mode::Read)?.ok_or_else(conflict)?;
            if !record.matches(&node)? {
                return Err(conflict());
            }
            return Ok(node);
        }

        let target = kind.target(app);
        let pinned = fs::open(&target, Mode::Read)?.ok_or_else(conflict)?;
        if pinned.is_dir() != (kind == Kind::Folder) {
            return Err(conflict());
        }
        let bytes = shell::serialize(&target, app)?;
        let sha256 = Digest(Sha256::digest(&bytes).into());
        let node = fs::create(parent, kind.name(), false)?;
        if let Err(error) = write_link(node.file(), &bytes, sha256) {
            // This is still the exclusive handle from FILE_CREATE.
            fs::remove(node)?;
            return Err(error);
        }
        self.receipt.shortcuts.push(Shortcut {
            kind,
            path,
            parent: parent.id(),
            target,
            id: node.id(),
            sha256,
        });
        // A failed receipt write is indeterminate. A retry must not adopt an occupied name.
        self.persist(file)?;
        Ok(node)
    }
}

fn write_link(mut file: &File, bytes: &[u8], expected: Digest) -> R<()> {
    file.write_all(bytes)?;
    file.sync_all()?;
    if crate::digest(file)? != expected {
        return Err(MaintenanceError::new(ErrorKind::Io, "shell link"));
    }
    Ok(())
}

impl Shortcut {
    // The receipt binds the verified target, working directory and zero arguments
    // to these exact bytes. Never let Shell parse a user replacement.
    fn matches(&self, node: &Node) -> R<bool> {
        let same_path = self.path.as_os_str() == node.path().as_os_str();
        if !same_path || node.is_dir() || self.id != node.id() {
            return Ok(false);
        }
        let parent = node.path().parent().ok_or_else(invalid)?;
        if node.ancestor(parent) != Some(self.parent) || node.file().metadata()?.len() > MAX_LINK {
            return Ok(false);
        }
        Ok(crate::digest(node.file())? == self.sha256)
    }

    fn remove(&self, menu: Option<&MenuDir>) -> R<u32> {
        let base = shell::folder(self.kind)?;
        let path = if self.kind == Kind::Desktop {
            base.join(self.kind.name())
        } else {
            base.join(MENU_DIR).join(self.kind.name())
        };
        if path.as_os_str() != self.path.as_os_str() {
            return Ok(1);
        }
        let Some(node) = fs::open(&path, Mode::Modify)? else {
            return Ok(0);
        };
        if self.kind != Kind::Desktop {
            let dir = menu.ok_or_else(invalid)?;
            if node.ancestor(&base) != Some(dir.parent) {
                return Ok(1);
            }
        }
        if !self.matches(&node)? {
            return Ok(1);
        }
        fs::remove(node)?;
        Ok(0)
    }
}

impl MenuDir {
    fn remove(&self) -> R<u32> {
        if !self.created {
            return Ok(0);
        }
        let programs = shell::folder(Kind::Menu)?;
        let path = programs.join(MENU_DIR);
        if path.as_os_str() != self.path.as_os_str() {
            return Ok(1);
        }
        let Some(dir) = fs::open(&path, Mode::Modify)? else {
            return Ok(0);
        };
        if !dir.is_dir() || dir.id() != self.id || dir.ancestor(&programs) != Some(self.parent) {
            return Ok(1);
        }
        if !dir.empty()? {
            return Ok(1);
        }
        fs::remove(dir)?;
        Ok(0)
    }
}

fn retain_changed(result: R<u32>) -> R<u32> {
    match result {
        Err(error) if matches!(error.kind, ErrorKind::UnsafePath | ErrorKind::Conflict) => Ok(1),
        other => other,
    }
}

impl EntryReceipt {
    fn remove_links(&self) -> R<u32> {
        if self.intent.is_some() {
            return Err(invalid());
        }
        let mut kept = 0;
        for link in &self.shortcuts {
            let result = link.remove(self.menu_dir.as_ref());
            kept += retain_changed(result).map_err(at(link.kind.field()))?;
        }
        if let Some(dir) = &self.menu_dir {
            kept += retain_changed(dir.remove()).map_err(at("menu"))?;
        }
        Ok(kept)
    }
}

mod shell {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    use windows_core::{IUnknown, Interface, interface};
    use windows_sys::Win32::Foundation::{MAX_PATH, S_OK};
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        IStream_Read, IStream_Reset, IStream_Size, SHCreateMemStream, SLGP_RAWPATH, ShellLink,
    };

    use super::{ErrorKind, Kind, MAX_LINK, MaintenanceError, Path, PathBuf, R};

    // windows-sys exposes the factories, not the COM interfaces. Keep SDK vtable order
    // (shobjidl_core.h and objidl.h); no path-based IPersistFile or Resolve calls.
    #[interface("000214f9-0000-0000-c000-000000000046")]
    unsafe trait IShellLinkW: windows_core::IUnknown {
        fn get_path(&self, out: *mut u16, len: i32, data: *mut c_void, flags: u32) -> i32;
        fn get_id_list(&self, out: *mut *mut c_void) -> i32;
        fn set_id_list(&self, list: *const c_void) -> i32;
        fn get_description(&self, out: *mut u16, len: i32) -> i32;
        fn set_description(&self, text: *const u16) -> i32;
        fn get_working_directory(&self, out: *mut u16, len: i32) -> i32;
        fn set_working_directory(&self, path: *const u16) -> i32;
        fn get_arguments(&self, out: *mut u16, len: i32) -> i32;
        fn set_arguments(&self, text: *const u16) -> i32;
        fn get_hotkey(&self, out: *mut u16) -> i32;
        fn set_hotkey(&self, key: u16) -> i32;
        fn get_show_cmd(&self, out: *mut i32) -> i32;
        fn set_show_cmd(&self, cmd: i32) -> i32;
        fn get_icon_location(&self, out: *mut u16, len: i32, index: *mut i32) -> i32;
        fn set_icon_location(&self, path: *const u16, index: i32) -> i32;
        fn set_relative_path(&self, path: *const u16, reserved: u32) -> i32;
        fn resolve(&self, window: *mut c_void, flags: u32) -> i32;
        fn set_path(&self, path: *const u16) -> i32;
    }

    #[interface("00000109-0000-0000-c000-000000000046")]
    unsafe trait IPersistStream: windows_core::IUnknown {
        fn get_class_id(&self, out: *mut windows_core::GUID) -> i32;
        fn is_dirty(&self) -> i32;
        fn load(&self, stream: *mut c_void) -> i32;
        fn save(&self, stream: *mut c_void, clear: i32) -> i32;
        fn get_size_max(&self, size: *mut u64) -> i32;
    }

    fn failure(hr: i32) -> MaintenanceError {
        let mut error = MaintenanceError::new(ErrorKind::Io, "shell link");
        const HRESULT_WIN32: u32 = 0x8007_0000;
        if (hr as u32) & 0xffff_0000 == HRESULT_WIN32 {
            error.code = Some(hr & 0xffff);
        }
        error
    }

    fn ok(hr: i32) -> R<()> {
        if hr == S_OK {
            Ok(())
        } else {
            Err(failure(hr))
        }
    }

    struct Apartment;

    impl Apartment {
        fn enter() -> R<Self> {
            let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
            // Both S_OK and S_FALSE require CoUninitialize on this thread.
            if hr < 0 {
                Err(failure(hr))
            } else {
                Ok(Self)
            }
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    #[cfg(not(ref_setup_fixture))]
    pub(super) fn folder(kind: Kind) -> R<PathBuf> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;
        use windows_sys::Win32::UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Programs, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
        };

        let _apartment = Apartment::enter()?;
        let id = match kind {
            Kind::Desktop => FOLDERID_Desktop,
            Kind::Menu | Kind::Folder => FOLDERID_Programs,
        };
        let mut path = null_mut();
        // No creation or Shell traversal. fs::open verifies the complete chain.
        let hr = unsafe {
            SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut path)
        };
        let result = ok(hr).and_then(|()| {
            unsafe { windows_core::PWSTR(path).to_string() }
                .map(PathBuf::from)
                .map_err(|_| MaintenanceError::new(ErrorKind::UnsafePath, kind.field()))
        });
        unsafe { CoTaskMemFree(path.cast()) };
        result
    }

    #[cfg(ref_setup_fixture)]
    pub(super) fn folder(kind: Kind) -> R<PathBuf> {
        let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
        if !root.is_absolute() || root.parent().is_none() {
            return Err(MaintenanceError::new(ErrorKind::UnsafePath, kind.field()));
        }
        Ok(root.join(kind.field()))
    }

    fn link() -> R<(IShellLinkW, IPersistStream)> {
        let mut raw = null_mut();
        let iid = IShellLinkW::IID;
        unsafe {
            ok(CoCreateInstance(
                &ShellLink,
                null_mut(),
                CLSCTX_INPROC_SERVER,
                (&raw const iid).cast(),
                &mut raw,
            ))?;
            let link = IShellLinkW::from_raw(raw);
            let persist = link.cast().map_err(|e| failure(e.code().0))?;
            Ok((link, persist))
        }
    }

    fn wide(path: &Path) -> R<Vec<u16>> {
        let units: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        if units.len() > MAX_PATH as usize {
            return Err(MaintenanceError::new(ErrorKind::Capacity, "shell link"));
        }
        Ok(units)
    }

    fn verify(link: &IShellLinkW, target: &[u16], work: &[u16]) -> R<()> {
        let mut actual = [0; MAX_PATH as usize];
        let mut cwd = [0; MAX_PATH as usize];
        let mut args = [0; MAX_PATH as usize];
        let len = MAX_PATH as i32;
        unsafe {
            ok(link.get_path(actual.as_mut_ptr(), len, null_mut(), SLGP_RAWPATH as u32))?;
            ok(link.get_working_directory(cwd.as_mut_ptr(), len))?;
            ok(link.get_arguments(args.as_mut_ptr(), len))?;
        }
        if !actual.starts_with(target) || !cwd.starts_with(work) || args[0] != 0 {
            return Err(MaintenanceError::new(ErrorKind::Conflict, "shell link"));
        }
        Ok(())
    }

    pub(super) fn serialize(target: &Path, app: &Path) -> R<Vec<u8>> {
        let _apartment = Apartment::enter()?;
        let target = wide(target)?;
        let work = wide(app)?;
        let (source, writer) = link()?;
        let (saved, reader) = link()?;
        // Only load the stream just produced here, never a file from disk.
        unsafe {
            ok(source.set_path(target.as_ptr()))?;
            ok(source.set_working_directory(work.as_ptr()))?;
            let raw = SHCreateMemStream(null(), 0);
            if raw.is_null() {
                return Err(MaintenanceError::new(ErrorKind::Io, "memory stream"));
            }
            let stream = IUnknown::from_raw(raw);
            ok(writer.save(stream.as_raw(), 0))?;
            let mut size = 0;
            ok(IStream_Size(stream.as_raw(), &mut size))?;
            if size == 0 || size > MAX_LINK {
                return Err(MaintenanceError::new(ErrorKind::Capacity, "memory stream"));
            }
            ok(IStream_Reset(stream.as_raw()))?;
            ok(reader.load(stream.as_raw()))?;
            verify(&saved, &target, &work)?;
            let mut bytes = vec![0u8; size as usize];
            ok(IStream_Reset(stream.as_raw()))?;
            ok(IStream_Read(stream.as_raw(), bytes.as_mut_ptr().cast(), size as u32))?;
            Ok(bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALL: Id = Id([1; 16]);
    const APP: &str = r"D:\应用 工具\ref";
    const ADDED: EntryFlags = EntryFlags {
        added: true,
        existed: true,
        sep: true,
    };
    const NONE: Selection = Selection {
        desktop: false,
        menu: false,
    };

    fn envelope(receipt: EntryReceipt) -> Envelope {
        Envelope {
            schema: SCHEMA,
            install_id: INSTALL,
            receipt,
            sha256: Digest([0; 32]),
        }
    }

    fn reload(receipt: EntryReceipt) -> R<EntryReceipt> {
        let bytes = envelope(receipt).encode()?;
        Ok(Envelope::decode(&bytes, INSTALL, Path::new(APP))?.receipt)
    }

    #[test]
    fn intent_survives_restart_without_granting_removal() -> R<()> {
        let mut receipt = EntryReceipt::default();
        assert!(receipt.commit(true).is_err());
        assert!(receipt.commit(false).is_err());
        receipt.plan(ADDED)?;
        let mut receipt = reload(receipt)?;
        assert_eq!(receipt.confirmed, EntryFlags::default());
        assert_eq!(receipt.intent, Some(ADDED));
        assert!(receipt.remove_links().is_err());
        assert!(receipt.select(NONE).is_err());
        assert!(receipt.plan(EntryFlags::default()).is_err());
        receipt.plan(ADDED)?;
        receipt.commit(true)?;

        let mut receipt = reload(receipt)?;
        receipt.plan(ADDED)?;
        receipt.commit(true)?;
        assert!(receipt.commit(false).is_err());
        let changed = EntryFlags {
            sep: false,
            ..ADDED
        };
        assert!(receipt.plan(changed).is_err());
        assert_eq!(receipt.confirmed, ADDED);
        assert_eq!(receipt.intent, None);
        Ok(())
    }

    #[test]
    fn zero_commit_and_compensation_are_final() -> R<()> {
        let zero = EntryFlags::default();
        for plan in [zero, ADDED] {
            let mut receipt = EntryReceipt::default();
            let invalid = EntryFlags {
                added: false,
                ..ADDED
            };
            assert!(receipt.plan(invalid).is_err());
            receipt.plan(plan)?;
            assert_eq!(receipt.intent, Some(plan));
            if !plan.added {
                assert!(receipt.commit(true).is_err());
            }
            receipt.commit(false)?;
            let mut receipt = reload(receipt)?;
            receipt.commit(false)?;
            assert!(receipt.plan(ADDED).is_err());
            assert!(receipt.commit(true).is_err());
            assert_eq!(receipt.confirmed, zero);
            assert_eq!(receipt.intent, None);
            receipt.select(NONE)?;
            receipt.sealed = true;
            let mut receipt = reload(receipt)?;
            receipt.select(NONE)?;
            assert!(receipt.select(Selection { menu: true, ..NONE }).is_err());
            assert!(!receipt.desktop() && !receipt.menu());
        }
        Ok(())
    }

    #[test]
    fn malformed_or_foreign_receipts_never_authorize_removal() -> R<()> {
        let mut record = envelope(EntryReceipt::default());
        let app = Path::new(APP);
        let bytes = record.encode()?;
        assert!(Envelope::decode(&bytes, Id([2; 16]), app).is_err());
        assert!(Envelope::decode(&bytes[..bytes.len() - 1], INSTALL, app).is_err());
        let mut duplicate = br#"{"schema":1,"#.to_vec();
        duplicate.extend_from_slice(&bytes[1..]);
        assert!(Envelope::decode(&duplicate, INSTALL, app).is_err());
        record.sha256.0[0] ^= 1;
        let corrupt = serde_json::to_vec(&record).unwrap();
        assert!(Envelope::decode(&corrupt, INSTALL, app).is_err());

        let invalid = EntryReceipt {
            confirmed: ADDED,
            intent: Some(ADDED),
            committed: true,
            ..EntryReceipt::default()
        };
        assert!(reload(invalid).is_err());
        Ok(())
    }

    fn file_id(byte: u8) -> FileId {
        FileId {
            volume: 1,
            id: [byte; 16],
        }
    }

    fn menu_link(kind: Kind, id: u8) -> Shortcut {
        Shortcut {
            kind,
            path: Path::new(r"C:\menu\ref").join(kind.name()),
            parent: file_id(2),
            target: kind.target(Path::new(APP)),
            id: file_id(id),
            sha256: Digest([id; 32]),
        }
    }

    #[test]
    fn menu_requires_both_verified_targets_and_the_original_directory() -> R<()> {
        let mut receipt = EntryReceipt {
            committed: true,
            selection: Some(Selection { menu: true, ..NONE }),
            menu_dir: Some(MenuDir {
                path: r"C:\menu\ref".into(),
                parent: file_id(1),
                id: file_id(2),
                created: true,
            }),
            shortcuts: vec![menu_link(Kind::Menu, 3)],
            ..EntryReceipt::default()
        };
        receipt = reload(receipt)?;
        assert!(!receipt.menu());
        assert!(receipt.select(NONE).is_err());
        receipt.sealed = true;
        assert!(receipt.validate(Path::new(APP)).is_err());
        receipt.shortcuts.push(menu_link(Kind::Folder, 4));
        let mut receipt = reload(receipt)?;
        assert!(receipt.menu());
        assert!(!receipt.desktop());
        receipt.shortcuts[0].parent = file_id(5);
        assert!(receipt.validate(Path::new(APP)).is_err());
        receipt.shortcuts[0].parent = file_id(2);
        receipt.shortcuts[1].target = Path::new(APP).join(GUI);
        assert!(reload(receipt).is_err());
        Ok(())
    }

    #[test]
    fn busy_and_io_are_not_successful_retention() {
        for kind in [ErrorKind::Busy, ErrorKind::Io, ErrorKind::NeedsRecovery] {
            let error = MaintenanceError::new(kind, "desktop");
            assert_eq!(retain_changed(Err(error)).unwrap_err().kind, kind);
        }
        assert_eq!(retain_changed(Err(conflict())).unwrap(), 1);
        assert_eq!(retain_changed(Ok(0)).unwrap(), 0);
    }

    #[cfg(ref_setup_fixture)]
    #[test]
    fn fixture_uses_only_compiled_folders_and_serializes_in_memory() -> R<()> {
        let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
        assert_eq!(shell::folder(Kind::Desktop)?, root.join("desktop"));
        assert_eq!(shell::folder(Kind::Menu)?, root.join("menu"));
        assert_eq!(shell::folder(Kind::Folder)?, root.join("menu"));
        assert!(!shell::serialize(root, root)?.is_empty());
        Ok(())
    }

    #[cfg(ref_setup_fixture)]
    #[test]
    fn same_bytes_or_same_id_alone_do_not_authorize_deletion() -> R<()> {
        let parent = directory(&shell::folder(Kind::Desktop)?)?;
        let name = format!("ref-entry-{:032x}.tmp", rand::random::<u128>());
        let node = fs::create(&parent, &name, false)?;
        let bytes = shell::serialize(parent.path(), parent.path())?;
        let mut link = Shortcut {
            kind: Kind::Folder,
            path: node.path().into(),
            target: parent.path().into(),
            parent: parent.id(),
            id: node.id(),
            sha256: Digest(Sha256::digest(&bytes).into()),
        };
        write_link(node.file(), &bytes, link.sha256)?;
        assert!(link.matches(&node)?);
        link.id.id[0] ^= 1;
        assert!(!link.matches(&node)?);
        link.id = node.id();
        link.sha256.0[0] ^= 1;
        assert!(!link.matches(&node)?);
        fs::remove(node)
    }
}
