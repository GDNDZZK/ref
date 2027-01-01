//! Setup owns the PATH write. This ledger only records its explicit acknowledgement.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::fs::{self, FileId, Mode, Node};
use crate::{Digest, ErrorKind, Id, Locked, MaintenanceError, R};

const RECEIPT: &str = "entries.json";
const SCHEMA: u32 = 2;
const FRAME_BYTES: usize = 65536;
const MAX_FRAMES: usize = 9;
pub(crate) const RECEIPT_BYTES: u64 = (FRAME_BYTES * MAX_FRAMES + 1) as u64;
const UNUSED: u8 = b'\t';
const MAX_LINK: u64 = 1024 * 1024;
const MENU_DIR: &str = "ref";
const GUI: &str = "ref-gui.exe";

pub(crate) enum EntryAction {
    Plan(EntryFlags),
    Commit(bool),
    Shortcuts {
        desktop: bool,
        menu: bool,
        verify_only: bool,
    },
    Read,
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

    fn order(self) -> u8 {
        match self {
            Self::Desktop => 0,
            Self::Menu => 1,
            Self::Folder => 2,
        }
    }

    fn permitted(self, selected: Selection) -> bool {
        match self {
            Self::Desktop => selected.desktop,
            Self::Menu | Self::Folder => selected.menu,
        }
    }

    fn target(self, app: &Path) -> PathBuf {
        match self {
            Self::Desktop | Self::Menu => app.join(GUI),
            Self::Folder => app.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Shortcut {
    kind: Kind,
    path: PathBuf,
    parent: FileId,
    target: PathBuf,
    id: FileId,
    sha256: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[cfg(test)]
impl Selection {
    fn check_literal(self, app: &Path) -> R<()> {
        if self.desktop {
            shell::check_literal(app).map_err(at("desktop"))
        } else if self.menu {
            shell::check_literal(app).map_err(at("menu"))
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
        if error.stage != "state" {
            error.stage = field;
        }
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

    pub(crate) fn is_initial(&self) -> bool {
        !self.committed && self.intent.is_none()
    }

    // Both snapshots already satisfy validate. Exactly one new fact may appear.
    fn follows(&self, prev: &Self) -> R<()> {
        if prev.is_initial() {
            return self.intent.map(|_| ()).ok_or_else(invalid);
        }
        if let Some(intent) = prev.intent {
            let acknowledged = self.confirmed == intent || self.confirmed == EntryFlags::default();
            if !self.committed || !acknowledged || self.selection.is_some() {
                return Err(invalid());
            }
            return Ok(());
        }
        if prev.sealed || !self.committed || self.confirmed != prev.confirmed {
            return Err(invalid());
        }
        if prev.selection.is_none() {
            let empty = self.menu_dir.is_none() && self.shortcuts.is_empty();
            if self.selection.is_none() || !empty || self.sealed {
                return Err(invalid());
            }
            return Ok(());
        }
        if self.selection != prev.selection || !self.shortcuts.starts_with(&prev.shortcuts) {
            return Err(invalid());
        }
        // Path equality alone normalizes separators and dot components.
        for (old, new) in prev.shortcuts.iter().zip(&self.shortcuts) {
            if old.path.as_os_str() != new.path.as_os_str() {
                return Err(invalid());
            }
        }
        if let Some(old) = &prev.menu_dir {
            let new = self.menu_dir.as_ref().ok_or_else(invalid)?;
            if old != new || old.path.as_os_str() != new.path.as_os_str() {
                return Err(invalid());
            }
        }
        let directory = prev.menu_dir.is_none() && self.menu_dir.is_some();
        let links = self.shortcuts.len() - prev.shortcuts.len();
        if links + usize::from(directory) + usize::from(self.sealed) != 1 {
            return Err(invalid());
        }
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
            let named = dir.path.is_absolute() && dir.path.file_name() == Some(MENU_DIR.as_ref());
            if !selected.menu || !named || dir.id.volume != dir.parent.volume {
                return Err(invalid());
            }
        }
        let mut prev_order: Option<u8> = None;
        for link in &self.shortcuts {
            let order = link.kind.order();
            if !link.kind.permitted(selected) || prev_order.is_some_and(|prev| prev >= order) {
                return Err(invalid());
            }
            prev_order = Some(order);
            if link.target.as_os_str() != link.kind.target(app).as_os_str() {
                return Err(invalid());
            }
            let named =
                link.path.is_absolute() && link.path.file_name() == Some(link.kind.name().as_ref());
            if !named || link.parent.volume != link.id.volume {
                return Err(invalid());
            }
            if link.kind != Kind::Desktop {
                let dir = self.menu_dir.as_ref().ok_or_else(invalid)?;
                let expected = dir.path.join(kind_name(link.kind));
                if link.parent != dir.id || link.path.as_os_str() != expected.as_os_str() {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
}

fn kind_name(kind: Kind) -> &'static str {
    kind.name()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Envelope {
    schema: u32,
    install_id: Id,
    receipt: EntryReceipt,
    sha256: Digest,
    #[serde(skip)]
    used: usize,
    #[serde(skip)]
    torn: bool,
    #[serde(skip)]
    app: PathBuf,
    #[serde(skip)]
    image_hash: [u8; 32],
}

impl Envelope {
    fn encode(&mut self) -> R<Vec<u8>> {
        let body = serde_json::to_vec(&(self.schema, self.install_id, &self.receipt))
            .map_err(|_| invalid())?;
        self.sha256 = Digest(Sha256::digest(body).into());
        let bytes = serde_json::to_vec(self).map_err(|_| invalid())?;
        if bytes.len() > FRAME_BYTES - 2 {
            return Err(MaintenanceError::new(ErrorKind::Capacity, "state"));
        }
        Ok(bytes)
    }

    fn decode(bytes: &[u8], install: Id, app: &Path) -> R<Self> {
        let mut record: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if record.schema != SCHEMA
            || record.install_id != install
            || record.encode().map_err(|_| invalid())? != bytes
        {
            return Err(invalid());
        }
        record.receipt.validate(app)?;
        Ok(record)
    }

    fn has_prefix(&mut self, body: &[u8]) -> R<bool> {
        let mut encoded = self.encode().map_err(|_| invalid())?;
        encoded.resize(FRAME_BYTES - 2, b' ');
        Ok(encoded.starts_with(body))
    }

    fn append(&mut self, image: &mut [u8]) -> R<bool> {
        if self.torn || self.used != 0 && image_hash(image) != self.image_hash {
            return Err(invalid());
        }
        let previous = self.sha256;
        let body = self.encode()?;
        if self.used != 0 && self.sha256 == previous {
            return Ok(false);
        }
        if self.used == MAX_FRAMES {
            return Err(invalid());
        }
        let offset = self.used * FRAME_BYTES;
        let frame = &mut image[offset..offset + FRAME_BYTES];
        frame.fill(b' ');
        frame[0] = if self.used == 0 { b'[' } else { b',' };
        frame[1..=body.len()].copy_from_slice(&body);
        frame[FRAME_BYTES - 1] = b'\n';
        Ok(true)
    }

    fn persist(&mut self, file: &File) -> R<()> {
        self.write_image(file).map_err(at("state"))
    }

    #[cfg(ref_setup_fixture)]
    fn fixture(&self, case: &str) -> bool {
        let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
        self.app == root.join(case).join("ref")
    }

    fn write_image(&mut self, mut file: &File) -> R<()> {
        let mut image = if self.used == 0 {
            reserved_image()
        } else {
            read_bytes(file)?
        };
        let changed = self.append(&mut image)?;
        let next = decode_frames(&image, self.install_id, &self.app)?;
        if changed {
            let offset = self.used * FRAME_BYTES;
            let end = if self.used == 0 {
                image.len()
            } else {
                offset + FRAME_BYTES
            };
            file.seek(SeekFrom::Start(offset as u64))?;
            #[cfg(all(test, ref_setup_fixture))]
            if next.fixture("receipt-full") && next.receipt.selection.is_some() {
                use windows_sys::Win32::Foundation::ERROR_DISK_FULL;
                file.write_all(&image[offset..offset + 128])?;
                return Err(std::io::Error::from_raw_os_error(ERROR_DISK_FULL as i32).into());
            }
            file.write_all(&image[offset..end])?;
        }
        // A retry after an uncertain acknowledgement must still cross the barrier.
        #[cfg(ref_setup_fixture)]
        if next.receipt.committed && next.receipt.selection.is_none() {
            if next.fixture("commit-sync-twice") || changed && next.fixture("commit-sync-once") {
                return Err(MaintenanceError::new(ErrorKind::Io, "state"));
            }
        }
        file.sync_all()?;
        #[cfg(ref_setup_fixture)]
        if changed && next.receipt.intent.is_some() && next.fixture("plan-reread") {
            return Err(MaintenanceError::new(ErrorKind::Io, "state"));
        }
        if read_bytes(file)? != image {
            return Err(invalid());
        }
        *self = next;
        Ok(())
    }
}

fn reserved_image() -> Vec<u8> {
    let mut bytes = vec![UNUSED; FRAME_BYTES * MAX_FRAMES];
    bytes.push(b']');
    bytes
}

fn image_hash(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn read_bytes(mut file: &File) -> R<Vec<u8>> {
    if file.metadata()?.len() != RECEIPT_BYTES {
        return Err(invalid());
    }
    file.rewind()?;
    let mut bytes = vec![0; RECEIPT_BYTES as usize];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn unpad(mut bytes: &[u8]) -> &[u8] {
    while bytes.last() == Some(&b' ') {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

// Only a sequential prefix followed entirely by untouched reservation can be torn.
// It never contributes a fact, even if the JSON is complete and only LF is missing.
fn check_short(frame: &[u8], prev: &Envelope, app: &Path) -> R<()> {
    if !prev.receipt.committed || prev.receipt.sealed || frame[0] != b',' {
        return Err(invalid());
    }
    let end = frame
        .iter()
        .position(|b| *b == UNUSED)
        .ok_or_else(invalid)?;
    let body = &frame[1..end];
    if frame[end..].iter().any(|b| *b != UNUSED) {
        return Err(invalid());
    }

    // EOF alone does not prove that any canonical successor fits this frame.
    let mut next = prev.clone();
    if prev.receipt.selection.is_none() {
        for desktop in [false, true] {
            for menu in [false, true] {
                next.receipt.selection = Some(Selection { desktop, menu });
                if next.has_prefix(body)? {
                    return Ok(());
                }
            }
        }
        return Err(invalid());
    }
    let mut sealed = prev.clone();
    sealed.receipt.sealed = true;
    if sealed.receipt.validate(app).is_ok()
        && sealed.receipt.follows(&prev.receipt).is_ok()
        && sealed.has_prefix(body)?
    {
        return Ok(());
    }
    // Never invent a missing path or FileId. Only the outer checksum may be partial.
    let id = prev.install_id;
    let header = format!(r#"{{"schema":{SCHEMA},"installId":"{id}","receipt":"#);
    let bytes = body.strip_prefix(header.as_bytes()).ok_or_else(invalid)?;
    let mut de = serde_json::Deserializer::from_slice(bytes);
    next.receipt = EntryReceipt::deserialize(&mut de).map_err(|_| invalid())?;
    next.receipt.validate(app)?;
    next.receipt.follows(&prev.receipt)?;
    if !next.has_prefix(body)? {
        return Err(invalid());
    }
    Ok(())
}

fn decode_frames(bytes: &[u8], install: Id, app: &Path) -> R<Envelope> {
    if bytes.len() as u64 != RECEIPT_BYTES || bytes.last() != Some(&b']') {
        return Err(invalid());
    }
    let mut last: Option<Envelope> = None;
    let frames = &bytes[..bytes.len() - 1];
    for (index, frame) in frames.chunks_exact(FRAME_BYTES).enumerate() {
        if frame[FRAME_BYTES - 1] != b'\n' {
            let prev = last.as_mut().ok_or_else(invalid)?;
            if frame.iter().any(|b| *b != UNUSED) {
                check_short(frame, prev, app)?;
                prev.torn = true;
            }
            if frames[(index + 1) * FRAME_BYTES..]
                .iter()
                .any(|b| *b != UNUSED)
            {
                return Err(invalid());
            }
            break;
        }
        let delimiter = if index == 0 { b'[' } else { b',' };
        if frame[0] != delimiter {
            return Err(invalid());
        }
        let body = unpad(&frame[1..FRAME_BYTES - 1]);
        let mut next = Envelope::decode(body, install, app)?;
        if let Some(prev) = last {
            next.receipt.follows(&prev.receipt)?;
        } else if !next.receipt.is_initial() {
            return Err(invalid());
        }
        next.used = index + 1;
        last = Some(next);
    }
    let mut record = last.ok_or_else(invalid)?;
    record.app = app.into();
    record.image_hash = image_hash(bytes);
    Ok(record)
}

pub(crate) fn initialize(control: &Node, install: Id) -> R<FileId> {
    let node = fs::create(control, RECEIPT, false).map_err(at("state"))?;
    let mut record = Envelope {
        schema: SCHEMA,
        install_id: install,
        receipt: EntryReceipt::default(),
        sha256: Digest([0; 32]),
        used: 0,
        torn: false,
        app: control.path().parent().ok_or_else(invalid)?.into(),
        image_hash: [0; 32],
    };
    record.persist(node.file())?;
    Ok(node.id())
}

fn load(root: &Locked, mode: Mode) -> R<(Node, Envelope)> {
    let owner = root.owner();
    let node = owner.checked(RECEIPT, owner.entries, false, mode)?;
    let record = decode_frames(&read_bytes(node.file())?, owner.install_id, &owner.app)?;
    Ok((node, record))
}

pub(crate) struct PinnedReceipt {
    node: Node,
    pub(crate) receipt: EntryReceipt,
    pub(crate) digest: Digest,
}

impl PinnedReceipt {
    pub(crate) fn remove_links(&self) -> R<u32> {
        self.receipt.remove_links()
    }

    pub(crate) fn finish(self) -> R<()> {
        fs::remove(self.node).map_err(at("state"))
    }
}

pub(crate) fn snapshot(root: &Locked, mode: Mode) -> R<PinnedReceipt> {
    if !matches!(mode, Mode::Read | Mode::SlotWrite | Mode::Modify) {
        return Err(invalid());
    }
    let (node, record) = load(root, mode).map_err(at("state"))?;
    if record.receipt.intent.is_some() {
        return Err(invalid());
    }
    if mode == Mode::SlotWrite {
        record.resync(node.file()).map_err(at("state"))?;
    }
    if mode == Mode::Modify {
        fs::check_movable(&node).map_err(at("state"))?;
    }
    Ok(PinnedReceipt {
        node,
        receipt: record.receipt,
        digest: Digest(record.image_hash),
    })
}

pub(crate) fn entries(root: &Locked, action: EntryAction) -> R<EntryReceipt> {
    let mode = match action {
        EntryAction::Read => Mode::Read,
        _ => Mode::SlotWrite,
    };
    let (node, mut record) = load(root, mode).map_err(at("state"))?;
    if mode == Mode::SlotWrite && record.torn {
        return Err(invalid());
    }
    let file = node.file();
    match action {
        EntryAction::Read => return Ok(record.receipt),
        EntryAction::Plan(flags) => record.receipt.plan(flags)?,
        EntryAction::Commit(added) => record.receipt.commit(added)?,
        EntryAction::Shortcuts {
            desktop,
            menu,
            verify_only,
        } => {
            record.install_links(file, Selection { desktop, menu }, verify_only)?;
            return Ok(record.receipt);
        }
    }
    record.persist(file)?;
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
    fn resync(&self, file: &File) -> R<()> {
        file.sync_all()?;
        if image_hash(&read_bytes(file)?) != self.image_hash {
            return Err(invalid());
        }
        Ok(())
    }

    fn verify_links(&self, file: &File, selected: Selection) -> R<()> {
        if !self.receipt.sealed {
            return Err(invalid());
        }
        retry(self.receipt.selection == Some(selected))?;
        let mut pins = Vec::new();
        for link in &self.receipt.shortcuts {
            let original = link
                .original(self.receipt.menu_dir.as_ref(), Mode::Read)
                .and_then(|node| node.ok_or_else(conflict))
                .map_err(at(link.kind.field()))?;
            pins.push(original);
        }
        self.resync(file).map_err(at("state"))
    }

    fn install_links(&mut self, file: &File, selected: Selection, verify_only: bool) -> R<()> {
        // A closed owner gate must never turn a replayed earlier image into a new write.
        if verify_only || self.receipt.sealed {
            return self.verify_links(file, selected);
        }
        self.receipt.select(selected)?;
        self.persist(file)?;
        let app = self.app.clone();
        // Desktop and Start Menu shortcuts are independent best-effort options.
        // Only receipt/state corruption aborts installation; shortcut failures leave
        // existing user files intact and seal the subset that actually succeeded.
        if selected.desktop {
            let desktop = shell::check_literal(&app)
                .and_then(|()| shell::folder(Kind::Desktop))
                .and_then(|path| directory(&path))
                .and_then(|dir| self.publish(file, &app, &dir, Kind::Desktop))
                .map_err(at("desktop"));
            if let Err(error) = desktop
                && fatal_entry(&error)
            {
                return Err(error);
            }
        }
        if selected.menu {
            let menu = shell::check_literal(&app)
                .and_then(|()| self.menu_dir(file))
                .map_err(at("menu"));
            match menu {
                Ok(dir) => {
                    for kind in [Kind::Menu, Kind::Folder] {
                        let published = self.publish(file, &app, &dir, kind).map_err(at("menu"));
                        if let Err(error) = published
                            && fatal_entry(&error)
                        {
                            return Err(error);
                        }
                    }
                }
                Err(error) if fatal_entry(&error) => return Err(error),
                Err(_) => {}
            }
        }
        self.receipt.sealed = true;
        self.persist(file)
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

fn fatal_entry(error: &MaintenanceError) -> bool {
    error.stage == "state" || error.kind == ErrorKind::NeedsRecovery
}

fn original_directory(path: &Path, id: FileId) -> R<Option<Node>> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
        Ok(meta) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
            return Err(conflict());
        }
        Ok(_) => {}
    }
    match fs::open(path, Mode::Read)? {
        Some(node) if !node.is_dir() || node.id() != id => Err(conflict()),
        other => Ok(other),
    }
}

impl Shortcut {
    // The receipt binds the verified target, working directory and zero arguments
    // to these exact bytes. Never let Shell parse a user replacement.
    fn matches(&self, node: &Node) -> R<bool> {
        let same_path = self
            .path
            .as_os_str()
            .eq_ignore_ascii_case(node.path().as_os_str());
        if !same_path || node.is_dir() || self.id != node.id() {
            return Ok(false);
        }
        if node.file().metadata()?.len() > MAX_LINK {
            return Ok(false);
        }
        Ok(crate::digest(node.file())? == self.sha256)
    }

    fn original(&self, menu: Option<&MenuDir>, mode: Mode) -> R<Option<Node>> {
        let base = shell::folder(self.kind)?;
        let (parent, base_id) = if self.kind == Kind::Desktop {
            (base.clone(), self.parent)
        } else {
            (base.join(MENU_DIR), menu.ok_or_else(invalid)?.parent)
        };
        let path = parent.join(self.kind.name());
        if !path.as_os_str().eq_ignore_ascii_case(self.path.as_os_str()) {
            return Err(conflict());
        }
        let Some(_known) = original_directory(&base, base_id)? else {
            return Ok(None);
        };
        let _menu = if self.kind == Kind::Desktop {
            None
        } else {
            let Some(dir) = original_directory(&parent, self.parent)? else {
                return Ok(None);
            };
            Some(dir)
        };
        let Some(node) = fs::open(&path, mode)? else {
            return Ok(None);
        };
        if !self.matches(&node)? {
            return Err(conflict());
        }
        Ok(Some(node))
    }

    fn remove(&self, menu: Option<&MenuDir>) -> R<u32> {
        if let Some(node) = self.original(menu, Mode::Modify)? {
            fs::remove(node)?;
        }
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
        if !path.as_os_str().eq_ignore_ascii_case(self.path.as_os_str()) {
            return Ok(1);
        }
        let Some(_programs) = original_directory(&programs, self.parent)? else {
            return Ok(0);
        };
        let Some(original) = original_directory(&path, self.id)? else {
            return Ok(0);
        };
        // Release our own deny-delete handle, then recheck the exclusive object.
        drop(original);
        let Some(dir) = fs::open(&path, Mode::Modify)? else {
            return Ok(0);
        };
        if !dir.is_dir() || dir.id() != self.id {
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
        if hr == S_OK { Ok(()) } else { Err(failure(hr)) }
    }

    struct Apartment;

    impl Apartment {
        fn enter() -> R<Self> {
            let hr = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
            // Both S_OK and S_FALSE require CoUninitialize on this thread.
            if hr < 0 { Err(failure(hr)) } else { Ok(Self) }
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
        let hr =
            unsafe { SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut path) };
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

    pub(super) fn check_literal(path: &Path) -> R<()> {
        let units = path.as_os_str().encode_wide();
        if units.filter(|&unit| unit == u16::from(b'%')).count() > 1 {
            return Err(MaintenanceError::new(ErrorKind::UnsafePath, "shell link"));
        }
        Ok(())
    }

    pub(super) fn serialize(target: &Path, app: &Path) -> R<Vec<u8>> {
        check_literal(target)?;
        check_literal(app)?;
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
            ok(IStream_Read(
                stream.as_raw(),
                bytes.as_mut_ptr().cast(),
                size as u32,
            ))?;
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
            used: 0,
            torn: false,
            app: APP.into(),
            image_hash: [0; 32],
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

    fn decode_image(image: &[u8]) -> R<Envelope> {
        decode_frames(image, INSTALL, Path::new(APP))
    }

    fn advance(image: &mut [u8], record: &mut Envelope) -> R<()> {
        let used = record.used;
        let prefix = image[..used * FRAME_BYTES].to_owned();
        assert!(record.append(image)?);
        assert_eq!(prefix, &image[..used * FRAME_BYTES]);
        *record = decode_image(image)?;
        assert_eq!(record.used, used + 1);
        assert!(!record.torn);
        assert!(!record.append(image)?);
        Ok(())
    }

    fn sequence(selected: Selection, plan: EntryFlags, added: bool) -> R<Vec<u8>> {
        let mut image = reserved_image();
        let mut record = envelope(EntryReceipt::default());
        advance(&mut image, &mut record)?;
        assert!(record.receipt.is_initial());
        record.receipt.plan(plan)?;
        advance(&mut image, &mut record)?;
        assert_eq!(record.receipt.intent, Some(plan));
        assert!(record.receipt.remove_links().is_err());
        record.receipt.commit(added)?;
        advance(&mut image, &mut record)?;
        assert!(!record.receipt.is_initial());
        assert_eq!(
            record.receipt.confirmed,
            if added { plan } else { EntryFlags::default() }
        );
        record.receipt.select(selected)?;
        advance(&mut image, &mut record)?;
        if selected.desktop {
            let mut desktop = menu_link(Kind::Desktop, 5);
            desktop.path = r"C:\desktop\ref.lnk".into();
            desktop.parent = file_id(6);
            record.receipt.shortcuts.push(desktop);
            advance(&mut image, &mut record)?;
        }
        if selected.menu {
            record.receipt.menu_dir = Some(MenuDir {
                path: r"C:\menu\ref".into(),
                parent: file_id(1),
                id: file_id(2),
                created: added,
            });
            advance(&mut image, &mut record)?;
            for (kind, id) in [(Kind::Menu, 3), (Kind::Folder, 4)] {
                record.receipt.shortcuts.push(menu_link(kind, id));
                advance(&mut image, &mut record)?;
            }
        }
        record.receipt.sealed = true;
        advance(&mut image, &mut record)?;
        Ok(image)
    }

    #[test]
    fn bounded_frames() -> R<()> {
        let options = [
            NONE,
            Selection {
                desktop: true,
                ..NONE
            },
            Selection { menu: true, ..NONE },
            Selection {
                desktop: true,
                menu: true,
            },
        ];
        for selected in options {
            for (plan, added) in [
                (EntryFlags::default(), false),
                (ADDED, true),
                (ADDED, false),
            ] {
                let image = sequence(selected, plan, added)?;
                let expected = 5 + usize::from(selected.desktop) + 3 * usize::from(selected.menu);
                let frames: Vec<Envelope> = serde_json::from_slice(&image).unwrap();
                assert_eq!(frames.len(), expected);
                let record = decode_image(&image)?;
                assert_eq!(record.used, expected);
                assert_eq!(record.receipt.desktop(), selected.desktop);
                assert_eq!(record.receipt.menu(), selected.menu);
                assert!(record.receipt.sealed);
            }
        }
        let mut oversized = envelope(EntryReceipt::default());
        let mut link = menu_link(Kind::Desktop, 9);
        link.path = "x".repeat(FRAME_BYTES).into();
        oversized.receipt.shortcuts.push(link);
        assert_eq!(oversized.encode().unwrap_err().kind, ErrorKind::Capacity);
        Ok(())
    }

    fn rejected(image: &[u8]) {
        let error = decode_image(image).err().expect("invalid receipt accepted");
        assert_eq!(
            (error.kind, error.stage),
            (ErrorKind::NeedsRecovery, "state")
        );
    }

    fn replace_last(image: &[u8], count: usize, change: impl FnOnce(&mut Envelope)) -> R<Vec<u8>> {
        let mut copy = image.to_owned();
        let end = count * FRAME_BYTES;
        copy[end..MAX_FRAMES * FRAME_BYTES].fill(UNUSED);
        let mut record = decode_image(&copy)?;
        change(&mut record);
        let body = record.encode()?;
        let slot = &mut copy[end - FRAME_BYTES + 1..end - 1];
        slot.fill(b' ');
        slot[..body.len()].copy_from_slice(&body);
        Ok(copy)
    }

    fn check_interruptions(image: &[u8], index: usize) -> R<()> {
        let start = index * FRAME_BYTES;
        let mut cut = image.to_owned();
        cut[start..MAX_FRAMES * FRAME_BYTES].fill(UNUSED);
        let before = decode_image(&cut)?;
        let body = unpad(&image[start..start + FRAME_BYTES - 1]);
        let digest = b",\"sha256\":";
        let receipt_end = body
            .windows(digest.len())
            .rposition(|w| w == digest)
            .unwrap();
        let needs_new_object = (4..=7).contains(&index);
        let mut sealed_before = before.clone();
        sealed_before.receipt.sealed = true;
        for len in [
            1,
            12,
            body.len() / 2,
            receipt_end - 1,
            receipt_end,
            body.len() - 1,
            body.len(),
            FRAME_BYTES - 1,
        ] {
            let range = start..start + len;
            cut[range.clone()].copy_from_slice(&image[range]);
            let seal_prefix = before.receipt.selection.is_some()
                && sealed_before.has_prefix(&cut[start + 1..start + len])?;
            if !before.receipt.committed || (needs_new_object && len < receipt_end && !seal_prefix)
            {
                rejected(&cut);
                continue;
            }
            let mut lower = decode_image(&cut)?;
            assert!(lower.torn);
            assert_eq!(lower.used, index);
            assert_eq!(lower.sha256, before.sha256);
            assert_ne!(lower.image_hash, before.image_hash);
            assert!(lower.append(&mut cut).is_err());
        }
        Ok(())
    }
    fn check_short_prefixes(image: &[u8]) -> R<()> {
        let after = |index: usize, field: &str| {
            let start = index * FRAME_BYTES;
            let frame = &image[start..start + FRAME_BYTES];
            let offset = frame
                .windows(field.len())
                .position(|w| w == field.as_bytes())
                .unwrap();
            start + offset + field.len()
        };
        let end = MAX_FRAMES * FRAME_BYTES;
        let mut cut = image.to_owned();
        let body = after(3, "\"receipt\":{");
        cut[body..end].fill(UNUSED);
        assert!(decode_image(&cut)?.torn);
        cut[body..4 * FRAME_BYTES - 1].fill(b' ');
        rejected(&cut);

        for (index, field, impossible) in [
            (3, "\"selection\":", b'n'),
            (3, "\"added\":", b'f'),
            (8, "\"sealed\":", b'f'),
        ] {
            let value = after(index, field);
            cut.copy_from_slice(image);
            cut[value + 1..end].fill(UNUSED);
            let lower = decode_image(&cut)?;
            assert!(lower.torn && !lower.receipt.sealed);
            assert_eq!(lower.used, index);
            cut[value] = impossible;
            rejected(&cut);
        }
        for field in ["\"path\":\"", "\"id\":["] {
            let value = after(4, field);
            cut.copy_from_slice(image);
            cut[value + 1..end].fill(UNUSED);
            rejected(&cut);
        }
        Ok(())
    }

    #[test]
    fn interrupt_receipt() -> R<()> {
        let both = Selection {
            desktop: true,
            menu: true,
        };
        let image = sequence(both, ADDED, true)?;
        assert_eq!(decode_image(&image)?.used, MAX_FRAMES);
        rejected(&reserved_image());
        rejected(&envelope(EntryReceipt::default()).encode()?);
        for index in 1..MAX_FRAMES {
            check_interruptions(&image, index)?;
            rejected(&image[..index * FRAME_BYTES]);
        }
        check_short_prefixes(&image)?;
        rejected(&replace_last(&image, 1, |r| r.schema = 1)?);
        rejected(&replace_last(&image, 4, |r| r.install_id = Id([9; 16]))?);
        rejected(&replace_last(&image, 4, |r| {
            r.receipt.confirmed.sep = false
        })?);
        rejected(&replace_last(&image, 7, |r| {
            r.receipt.menu_dir.as_mut().unwrap().parent = file_id(8)
        })?);
        rejected(&replace_last(&image, 8, |r| {
            r.receipt.shortcuts[0].parent = file_id(8)
        })?);
        let mut bad = image.clone();
        *bad.last_mut().unwrap() = b' ';
        rejected(&bad);
        let range = 3 * FRAME_BYTES..4 * FRAME_BYTES;
        for byte in [0, UNUSED] {
            bad.clone_from(&image);
            bad[range.clone()].fill(byte);
            rejected(&bad);
        }
        bad.clone_from(&image);
        bad.copy_within(FRAME_BYTES..2 * FRAME_BYTES, 3 * FRAME_BYTES);
        rejected(&bad);
        bad.clone_from(&image);
        bad.copy_within(4 * FRAME_BYTES..5 * FRAME_BYTES, 3 * FRAME_BYTES);
        rejected(&bad);
        let mut short = sequence(NONE, ADDED, true)?;
        short[5 * FRAME_BYTES] = b',';
        rejected(&short);
        let end = 4 * FRAME_BYTES;
        short[end..MAX_FRAMES * FRAME_BYTES].fill(UNUSED);
        let hash = unpad(&short[..end - 1]).len() - 3;
        short[hash] = if short[hash] == b'0' { b'1' } else { b'0' };
        rejected(&short);
        short[end - 1] = UNUSED;
        rejected(&short);
        short[hash..end].fill(UNUSED);
        short[hash - 1] = b'\n';
        rejected(&short);
        short[hash - 1] = b'"';
        short[hash] = b'!';
        rejected(&short);
        #[cfg(ref_setup_fixture)]
        interrupt_file()?;
        Ok(())
    }

    #[cfg(ref_setup_fixture)]
    fn interrupt_file() -> R<()> {
        let parent = directory(Path::new(env!("REF_SETUP_FIXTURE_ROOT")))?;
        for case in [
            "plan-reread",
            "commit-sync-once",
            "commit-sync-twice",
            "receipt-full",
        ] {
            let name = format!("receipt-{:032x}.tmp", rand::random::<u128>());
            let node = fs::create(&parent, &name, false)?;
            let id = node.id();
            let mut record = envelope(EntryReceipt::default());
            record.app = parent.path().join(case).join("ref");
            record.persist(node.file())?;
            record.receipt.plan(ADDED)?;
            if case != "plan-reread" {
                record.persist(node.file())?;
                record.receipt.commit(true)?;
            }
            let full = case == "receipt-full";
            if full {
                record.persist(node.file())?;
                record.receipt.select(NONE)?;
            }
            let before = read_bytes(node.file())?;
            let error = at("menu")(record.persist(node.file()).unwrap_err());
            assert_eq!(error.stage, "state");
            assert_eq!(
                error.kind,
                if full {
                    ErrorKind::Capacity
                } else {
                    ErrorKind::Io
                }
            );
            drop(node);

            let path = parent.path().join(name);
            let reopened = fs::open(&path, Mode::SlotWrite)?.ok_or_else(invalid)?;
            assert_eq!(reopened.id(), id);
            let after = read_bytes(reopened.file())?;
            let prefix = record.used * FRAME_BYTES;
            assert_eq!(before[..prefix], after[..prefix]);
            let mut retry = decode_frames(&after, INSTALL, &record.app)?;
            assert_eq!(retry.torn, full);
            let result = retry.persist(reopened.file());
            match case {
                "receipt-full" => assert_eq!(result.unwrap_err().kind, ErrorKind::NeedsRecovery),
                "commit-sync-twice" => assert_eq!(result.unwrap_err().kind, ErrorKind::Io),
                _ => result?,
            }
            assert_eq!(read_bytes(reopened.file())?, after);
            drop(reopened);
            let cleanup = fs::open(&path, Mode::Modify)?.ok_or_else(invalid)?;
            assert_eq!(cleanup.id(), id);
            fs::remove(cleanup)?;
        }
        Ok(())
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
        // A partial subset can now seal cleanly (e.g., if one shortcut failed).
        receipt.sealed = true;
        receipt = reload(receipt)?;
        assert!(!receipt.menu());
        receipt.sealed = false;
        receipt.shortcuts.push(menu_link(Kind::Folder, 4));
        let mut receipt = reload(receipt)?;
        assert!(receipt.menu());
        assert!(!receipt.desktop());
        receipt.shortcuts.swap(0, 1);
        assert!(receipt.validate(Path::new(APP)).is_err());
        receipt.shortcuts.swap(0, 1);
        let dir = receipt.menu_dir.take();
        assert!(receipt.validate(Path::new(APP)).is_err());
        receipt.menu_dir = dir;
        receipt.shortcuts[0].parent = file_id(5);
        assert!(receipt.validate(Path::new(APP)).is_err());
        receipt.shortcuts[0].parent = file_id(2);
        receipt.shortcuts[1].target = Path::new(APP).join(GUI);
        assert!(reload(receipt).is_err());
        Ok(())
    }

    #[test]
    fn literal_link_target() -> R<()> {
        let ordinary = Path::new(APP);
        shell::check_literal(ordinary)?;
        shell::check_literal(Path::new(r"C:\100% safe\ref"))?;
        for value in [
            r"C:\%LOCALAPPDATA%\ref",
            r"C:\%REF_UNDEFINED%\ref",
            r"C:\x%a%y\ref",
        ] {
            let path = Path::new(value);
            NONE.check_literal(path)?;
            for desktop in [true, false] {
                let selection = Selection {
                    desktop,
                    menu: true,
                };
                let error = selection.check_literal(path).unwrap_err();
                assert_eq!(error.kind, ErrorKind::UnsafePath);
                assert_eq!(error.stage, if desktop { "desktop" } else { "menu" });
            }
        }
        #[cfg(ref_setup_fixture)]
        {
            let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
            let key = format!("REF_LITERAL_{:032X}", rand::random::<u128>());
            assert!(std::env::var_os(&key).is_none());
            let path = root.join(format!("%{key}%")).join("ref");
            for value in [None, Some(root.join("desktop")), Some(root.join("menu"))] {
                // Windows permits process environment changes; this key is private to this test.
                if let Some(value) = value {
                    unsafe { std::env::set_var(&key, value) };
                }
                assert_eq!(
                    shell::serialize(&path, root).unwrap_err().kind,
                    ErrorKind::UnsafePath
                );
                assert_eq!(
                    shell::serialize(root, &path).unwrap_err().kind,
                    ErrorKind::UnsafePath
                );
            }
            unsafe { std::env::remove_var(&key) };
        }
        Ok(())
    }

    #[cfg(ref_setup_fixture)]
    fn swap_parent(parent: &Path, link: &Shortcut, menu: Option<&MenuDir>) -> R<()> {
        let backup = parent.with_file_name(format!("original-{:032x}", rand::random::<u128>()));
        std::fs::rename(parent, &backup)?;
        std::fs::create_dir(parent)?;
        let child = if link.path.parent() == Some(parent) {
            let foreign = fs::create(&directory(parent)?, link.kind.name(), false)?;
            assert_eq!(retain_changed(link.remove(menu))?, 1);
            fs::remove(foreign)?;
            link.kind.name()
        } else {
            MENU_DIR
        };

        // Put the original item under the replacement parent, still locked.
        std::fs::rename(backup.join(child), parent.join(child))?;
        let held = crate::required(&link.path, Mode::Modify)?;
        assert_eq!(held.id(), link.id);
        assert_eq!(retain_changed(link.remove(menu))?, 1);
        if let Some(dir) = menu {
            assert_eq!(retain_changed(dir.remove())?, 1);
        }
        drop(held);
        std::fs::rename(parent.join(child), backup.join(child))?;
        std::fs::remove_dir(parent)?;
        std::fs::rename(backup, parent)?;
        Ok(())
    }

    #[cfg(ref_setup_fixture)]
    fn change_leaf(link: &Shortcut) -> R<()> {
        let original = crate::required(&link.path, Mode::Modify)?;
        assert_eq!(link.remove(None).unwrap_err().kind, ErrorKind::Busy);
        let parent = directory(link.path.parent().unwrap())?;
        let name = format!("old-{:032x}", rand::random::<u128>());
        let moved = fs::move_new(original, &parent, &name)?;
        let mut bytes = Vec::new();
        moved.file().read_to_end(&mut bytes)?;
        let copy = fs::create(&parent, link.kind.name(), false)?;
        write_link(copy.file(), &bytes, link.sha256)?;
        let copy_id = copy.id();
        drop(copy);
        assert_eq!(retain_changed(link.remove(None))?, 1);
        let copy = crate::required(&link.path, Mode::Modify)?;
        assert_eq!(copy.id(), copy_id);
        fs::remove(copy)?;
        drop(fs::move_new(moved, &parent, link.kind.name())?);

        let changed = crate::required(&link.path, Mode::SlotWrite)?;
        changed.file().write_all(&[bytes[0] ^ 1])?;
        drop(changed);
        assert_eq!(retain_changed(link.remove(None))?, 1);
        let restore = crate::required(&link.path, Mode::SlotWrite)?;
        assert_eq!(restore.id(), link.id);
        write_link(restore.file(), &bytes, link.sha256)
    }

    #[cfg(ref_setup_fixture)]
    #[test]
    fn shortcut_parent_changed() -> R<()> {
        let root = directory(Path::new(env!("REF_SETUP_FIXTURE_ROOT")))?;
        let name = format!("应用 工具-{:032x}", rand::random::<u128>());
        drop(fs::create(&root, &name, true)?);
        let app = root.path().join(name);
        let dir = directory(&app)?;
        drop(fs::create(&dir, GUI, false)?);
        let ledger = fs::create(&dir, RECEIPT, false)?;
        let mut file = ledger.file();
        let mut record = envelope(EntryReceipt::default());
        record.app = app.clone();
        record.persist(file)?;
        record.receipt.plan(ADDED)?;
        record.persist(file)?;
        record.receipt.commit(true)?;
        record.persist(file)?;
        let committed = read_bytes(file)?;
        let both = Selection {
            desktop: true,
            menu: true,
        };
        record.receipt.select(both)?;
        record.persist(file)?;

        let desktop = shell::folder(Kind::Desktop)?;
        drop(record.publish(file, &app, &directory(&desktop)?, Kind::Desktop)?);
        let link = record.receipt.find(Kind::Desktop).unwrap();
        swap_parent(&desktop, link, None)?;
        change_leaf(link)?;

        let menu = record.menu_dir(file)?;
        let mut before = decode_frames(&read_bytes(file)?, INSTALL, &app)?;
        drop(record.publish(file, &app, &menu, Kind::Menu)?);
        drop(menu);
        let link = record.receipt.find(Kind::Menu).unwrap();
        let group = record.receipt.menu_dir.as_ref().unwrap();
        swap_parent(&shell::folder(Kind::Menu)?, link, Some(group))?;
        swap_parent(&group.path, link, Some(group))?;

        let menu = record.menu_dir(file)?;
        let mut partial = decode_frames(&read_bytes(file)?, INSTALL, &app)?;
        drop(record.publish(file, &app, &menu, Kind::Folder)?);
        let occupied = before.publish(file, &app, &menu, Kind::Menu).unwrap_err();
        assert_eq!(occupied.kind, ErrorKind::Conflict);
        let occupied = partial
            .publish(file, &app, &menu, Kind::Folder)
            .unwrap_err();
        assert_eq!(occupied.kind, ErrorKind::Conflict);
        drop(menu);

        record.install_links(file, both, false)?;
        let sealed = read_bytes(file)?;
        assert!(record.receipt.sealed);
        record.install_links(file, both, true)?;
        assert!(record.install_links(file, NONE, true).is_err());
        assert_eq!(read_bytes(file)?, sealed);

        assert_eq!(before.receipt.remove_links()?, 1);
        assert_eq!(partial.receipt.remove_links()?, 1);
        let folder = record.receipt.find(Kind::Folder).unwrap();
        assert!(folder.matches(&crate::required(&folder.path, Mode::Read)?)?);
        assert_eq!(record.receipt.remove_links()?, 0);
        assert_eq!(record.receipt.remove_links()?, 0);
        assert!(record.install_links(file, both, true).is_err());
        assert_eq!(read_bytes(file)?, sealed);

        // Replay a valid old image between the owner's gate decision and the actual open.
        let id = ledger.id();
        file.rewind()?;
        file.write_all(&committed)?;
        drop(ledger);
        let path = app.join(RECEIPT);
        let reopened = crate::required(&path, Mode::SlotWrite)?;
        assert_eq!(reopened.id(), id);
        let mut old = decode_frames(&read_bytes(reopened.file())?, INSTALL, &app)?;
        for selected in [both, NONE] {
            let error = old
                .install_links(reopened.file(), selected, true)
                .unwrap_err();
            assert_eq!(
                (error.kind, error.stage),
                (ErrorKind::NeedsRecovery, "state")
            );
        }
        assert_eq!(read_bytes(reopened.file())?, committed);
        assert!(fs::open(&desktop.join(Kind::Desktop.name()), Mode::Read)?.is_none());
        assert!(fs::open(&shell::folder(Kind::Menu)?.join(MENU_DIR), Mode::Read)?.is_none());
        drop(reopened);
        let ledger = crate::required(&path, Mode::Modify)?;
        assert_eq!(ledger.id(), id);
        fs::remove(ledger)?;
        fs::remove(crate::required(&app.join(GUI), Mode::Modify)?)?;
        drop(dir);
        fs::remove(crate::required(&app, Mode::Modify)?)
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

    #[cfg(ref_setup_fixture)]
    #[test]
    fn partial_shortcut_failure_seals_and_preserves_existing() -> R<()> {
        let root = directory(Path::new(env!("REF_SETUP_FIXTURE_ROOT")))?;
        let name = format!("partial-shortcuts-{:032x}", rand::random::<u128>());
        drop(fs::create(&root, &name, true)?);
        let app = root.path().join(name);
        let dir = directory(&app)?;
        drop(fs::create(&dir, GUI, false)?);
        let desktop_dir = shell::folder(Kind::Desktop)?;
        let occupied = desktop_dir.join(Kind::Desktop.name());
        std::fs::write(&occupied, b"user-shortcut")?;
        let ledger = fs::create(&dir, RECEIPT, false)?;
        let file = ledger.file();
        let mut record = envelope(EntryReceipt::default());
        record.app = app.clone();
        record.persist(file)?;
        record.receipt.plan(ADDED)?;
        record.persist(file)?;
        record.receipt.commit(true)?;
        record.persist(file)?;
        let both = Selection {
            desktop: true,
            menu: true,
        };
        record.install_links(file, both, false)?;
        assert!(record.receipt.sealed);
        assert!(!record.receipt.desktop());
        assert!(record.receipt.menu());
        assert_eq!(std::fs::read(&occupied)?, b"user-shortcut");
        assert_eq!(record.receipt.remove_links()?, 0);
        assert_eq!(std::fs::read(&occupied)?, b"user-shortcut");
        std::fs::remove_file(&occupied)?;
        fs::remove(ledger)?;
        fs::remove(crate::required(&app.join(GUI), Mode::Modify)?)?;
        drop(dir);
        fs::remove(crate::required(&app, Mode::Modify)?)
    }
}
