//! The registry is a projection of the active generation, not an ownership database.
use std::io::SeekFrom;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::System::Registry::*;

use super::*;
use txn::{Garbage, Manifest, Removal, Txn};

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn reg_error(code: u32) -> MaintenanceError {
    let mut e = MaintenanceError::new(ErrorKind::Registry, "uninstall registry value");
    e.code = Some(code as i32);
    e
}

fn checked(code: u32) -> R<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(reg_error(code))
    }
}

pub(crate) struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    pub fn open(write: bool) -> R<Option<Self>> {
        let name = wide(&format!(
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{APP_ID}_is1"
        ));
        let access = KEY_QUERY_VALUE | KEY_WOW64_64KEY | if write { KEY_SET_VALUE } else { 0 };
        let mut handle = null_mut();
        // SAFETY: the UTF-16 name lives through the call; only a successful open owns a key.
        let code =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, access, &mut handle) };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        checked(code)?;
        Ok(Some(Self(handle)))
    }

    pub fn display(&self) -> R<String> {
        self.string("DisplayVersion")
    }

    pub fn existing(write: bool) -> R<Self> {
        Self::open(write)?.ok_or_else(|| reg_error(ERROR_FILE_NOT_FOUND))
    }

    fn value(&self, name: &str) -> R<Option<Vec<u16>>> {
        let mut data = vec![0u16; 32768];
        let mut bytes = (data.len() * 2) as u32;
        let mut kind = 0;
        // Query the original bytes, never expand strings or repair a missing terminator.
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                wide(name).as_ptr(),
                null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        checked(code)?;
        data.truncate(bytes as usize / 2);
        if kind != REG_SZ
            || bytes % 2 != 0
            || data.last() != Some(&0)
            || data[..data.len() - 1].contains(&0)
        {
            return Err(reg_error(13));
        }
        Ok(Some(data))
    }

    fn string(&self, name: &str) -> R<String> {
        let mut data = self
            .value(name)?
            .ok_or_else(|| reg_error(ERROR_FILE_NOT_FOUND))?;
        data.pop();
        String::from_utf16(&data).map_err(|_| reg_error(13))
    }

    fn set(&self, name: &str, value: &str) -> R<()> {
        let data = wide(value);
        checked(unsafe {
            RegSetValueExW(
                self.0,
                wide(name).as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast(),
                (2 * data.len()) as u32,
            )
        })
    }

    fn flush(&self) -> R<()> {
        checked(unsafe { RegFlushKey(self.0) })
    }

    fn location(&self) -> R<PathBuf> {
        let raw = self.string("InstallLocation")?;
        let location = PathBuf::from(raw.strip_suffix('\\').unwrap_or(&raw));
        ensure(
            location.is_absolute() && !location.as_os_str().as_encoded_bytes().ends_with(b"\\"),
        )?;
        Ok(location)
    }

    pub fn verify(&self, owner: &Identity) -> R<()> {
        self.check_layout(&owner.app, &owner.uninstaller)
    }

    pub fn first(&self, app: &Path, exe: &Path, display: &str) -> R<()> {
        self.check_layout(app, exe)?;
        ensure(
            self.display()? == display
                && self.value("RefInstallId")?.is_none()
                && self.value("RefOwnerHash")?.is_none(),
        )
    }

    fn check_layout(&self, app: &Path, exe: &Path) -> R<()> {
        let actual = uninstall_exe(&self.string("UninstallString")?)?;
        ensure(
            self.location()?.as_os_str() == app.as_os_str()
                && self.string("DisplayName")? == "ref"
                && actual.as_os_str() == exe.as_os_str(),
        )
    }

    pub fn anchors(&self, id: Id, hash: Digest) -> R<()> {
        ensure(
            self.string("RefInstallId")? == id.to_string()
                && self.string("RefOwnerHash")? == hash.to_string(),
        )
    }

    #[cfg(all(test, ref_setup_fixture))]
    pub(super) fn fixture_anchor(&self, owner: &Identity) -> R<()> {
        let app = Path::new(env!("REF_SETUP_FIXTURE_ROOT"))
            .join("generations")
            .join("ref");
        ensure(owner.app == app && self.location()? == app)?;
        let bytes = serde_json::to_vec(owner).map_err(|_| identity_error())?;
        let sum = Digest(Sha256::digest(bytes).into());
        self.set("RefOwnerHash", &sum.to_string())?;
        self.flush()?;
        self.anchors(owner.install_id, sum)
    }

    pub fn bind_first(&self, owner: &Identity, hash: Digest, display: &str) -> R<()> {
        self.verify(owner)?;
        ensure(
            self.string("DisplayVersion")? == display
                && self.value("RefInstallId")?.is_none()
                && self.value("RefOwnerHash")?.is_none(),
        )?;
        self.set("RefInstallId", &owner.install_id.to_string())?;
        self.set("RefOwnerHash", &hash.to_string())?;
        self.flush()?;
        self.anchors(owner.install_id, hash)
    }
}

fn uninstall_exe(command: &str) -> R<PathBuf> {
    let quoted = command.strip_suffix(" /LOG").unwrap_or(command);
    let raw = quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(identity_error)?;
    let exe = PathBuf::from(raw);
    ensure(!raw.contains('"') && exe.is_absolute() && exe.extension() == Some("exe".as_ref()))?;
    Ok(exe)
}

pub(crate) fn registered_app() -> R<Option<PathBuf>> {
    let Some(key) = Key::open(false)? else {
        return Ok(None);
    };
    let app = key.location()?;
    check_app(&app)?;
    let exe = uninstall_exe(&key.string("UninstallString")?)?;
    let control = app.join(CONTROL);
    let name = exe.file_name().ok_or_else(identity_error)?;
    ensure(control.join(name).as_os_str() == exe.as_os_str())?;
    let dir = required(&app, Mode::Read)?;
    let file = required(&exe, Mode::Read)?;
    ensure(
        dir.is_dir()
            && !file.is_dir()
            && file.ancestor(&app) == Some(dir.id())
            && file.id().volume == dir.id().volume,
    )?;
    Ok(Some(app))
}

pub(crate) fn exclude_registered(app: &Path) -> R<()> {
    if let Some(registered) = registered_app()? {
        let other = required(&registered, Mode::Read)?;
        ensure(other.is_dir() && fs::directory_id(app)? != other.id())?;
    }
    Ok(())
}

/// A strictly checked REG_SZ with one terminator has a unique UTF-16 representation.
/// Thus storing the display string loses neither the registry type nor any raw bytes.
pub(crate) fn display(root: &Locked, want: &str, allow_from: Option<&str>, writing: bool) -> R<()> {
    root.recheck()?;
    let key = Key::existing(writing)?;
    key.verify(&root.owner)?;
    let raw = serde_json::to_vec(&root.owner).map_err(|_| identity_error())?;
    key.anchors(root.owner.install_id, Digest(Sha256::digest(raw).into()))?;
    let actual = key.string("DisplayVersion")?;
    if actual != want {
        if !writing || allow_from != Some(actual.as_str()) {
            return Err(reg_error(13));
        }
        key.set("DisplayVersion", want)?;
    }
    if allow_from.is_some() {
        key.flush()?;
        ensure(key.string("DisplayVersion")? == want)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub(crate) enum Phase {
    Installing = 1,
    Ready,
    Preparing,
    Prepared,
    Committed,
    RolledBack,
    Removing,
    RemovedPayload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct State {
    pub seq: u64,
    pub install_id: Id,
    pub phase: Phase,
    pub current: Option<Manifest>,
    pub pending: Option<Txn>,
    pub last: Option<Outcome>,
    pub cache: Option<Txn>,
    pub garbage: Option<Garbage>,
    pub entry_open: bool,
    pub removal: Option<Removal>,
}

impl State {
    pub fn initial(install_id: Id) -> Self {
        Self {
            seq: 0,
            install_id,
            phase: Phase::Installing,
            current: None,
            pending: None,
            last: None,
            cache: None,
            garbage: None,
            entry_open: false,
            removal: None,
        }
    }

    pub fn current(&self) -> R<&Manifest> {
        self.current.as_ref().ok_or_else(recovery)
    }

    pub fn pending(&self, id: Id) -> R<&Txn> {
        self.pending
            .as_ref()
            .filter(|tx| tx.tx_id == id)
            .ok_or_else(recovery)
    }
}

pub(crate) const SLOT_BYTES: usize = 16 * 1024 * 1024;
const HEADER: usize = 48;
const MAGIC: &[u8; 8] = b"REFOWN01";

/// Count using the exact persisted serde representation, without materializing large JSON.
pub(crate) fn check_budget(upper: &State) -> R<()> {
    struct Counter(usize);
    impl Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut count = Counter(HEADER + 32);
    serde_json::to_writer(&mut count, upper).map_err(|_| recovery())?;
    // Leave room for the bounded diagnostic and phase names in the final decision.
    if count.0 > SLOT_BYTES - 65536 {
        return Err(MaintenanceError::new(ErrorKind::Capacity, "state"));
    }
    Ok(())
}

pub(crate) fn frame(state: &State) -> R<Vec<u8>> {
    let body = serde_json::to_vec(state).map_err(|_| recovery())?;
    if body.len() > SLOT_BYTES - HEADER - 32 {
        return Err(MaintenanceError::new(ErrorKind::Capacity, "state slot"));
    }
    let mut data = Vec::with_capacity(HEADER + body.len() + 32);
    data.extend(MAGIC);
    data.extend(1u32.to_le_bytes());
    data.extend((state.phase as u32).to_le_bytes());
    data.extend(state.seq.to_le_bytes());
    data.extend(state.install_id.0);
    data.extend((body.len() as u32).to_le_bytes());
    data.extend([0; 4]);
    data.extend(body);
    let sum = Sha256::digest(&data);
    data.extend(sum);
    Ok(data)
}

pub(crate) fn decode(raw: &[u8], id: Id, slot: usize) -> R<Option<State>> {
    if raw.len() < HEADER + 32 || raw.len() > SLOT_BYTES {
        return Ok(None);
    }
    let end = raw.len() - 32;
    if Sha256::digest(&raw[..end])[..] != raw[end..] {
        return Ok(None);
    }
    // A checksummed foreign schema/installation is not a torn write. Do not fall back.
    let state: State = serde_json::from_slice(&raw[HEADER..end]).map_err(|_| recovery())?;
    if state.install_id != id
        || state.seq == 0
        || (state.seq - 1) % 2 != slot as u64
        || frame(&state)? != raw
    {
        return Err(recovery());
    }
    state.validate().map_err(|_| recovery())?;
    Ok(Some(state))
}

fn read_slot(mut file: &File, id: Id, slot: usize) -> R<Option<State>> {
    if file.metadata()?.len() != SLOT_BYTES as u64 {
        return Err(recovery());
    }
    file.rewind()?;
    let mut data = vec![0; HEADER];
    file.read_exact(&mut data)?;
    let len = u32::from_le_bytes(data[40..44].try_into().unwrap()) as usize;
    if len == 0 || len > SLOT_BYTES - HEADER - 32 {
        return Ok(None);
    }
    data.resize(HEADER + len + 32, 0);
    file.read_exact(&mut data[HEADER..])?;
    decode(&data, id, slot)
}

// A torn next write and a lost *latest* decision cannot be distinguished.
fn select(a: Option<State>, b: Option<State>) -> R<State> {
    let (Some(a), Some(b)) = (a, b) else {
        return Err(recovery());
    };
    let (prev, active) = if a.seq < b.seq { (a, b) } else { (b, a) };
    active.follows(&prev)?;
    Ok(active)
}

fn slot(owner: &Identity, index: usize, mode: Mode) -> R<Node> {
    owner.checked(&format!("owner.{index}"), owner.slots[index], false, mode)
}

fn pair(owner: &Identity, a: &Node, b: &Node) -> R<State> {
    select(
        read_slot(a.file(), owner.install_id, 0)?,
        read_slot(b.file(), owner.install_id, 1)?,
    )
}

pub(crate) fn read(owner: &Identity) -> R<State> {
    pair(
        owner,
        &slot(owner, 0, Mode::SlotRead)?,
        &slot(owner, 1, Mode::SlotRead)?,
    )
}

fn check_tail(owner: &Identity, a: &Node, b: &Node) -> R<()> {
    ensure(pair(owner, a, b)?.phase == Phase::RemovedPayload)
}

pub(crate) fn persist_removed(owner: &Identity, slots: &[Node; 2], expected: &State) -> R<()> {
    if expected.phase != Phase::Removing || pair(owner, &slots[0], &slots[1])? != *expected {
        return Err(recovery());
    }
    let mut next = expected.clone();
    next.phase = Phase::RemovedPayload;
    let bytes = advance(&mut next, expected)?;
    let index = (expected.seq % 2) as usize;
    write_slot(slots[index].file(), &bytes, owner.install_id, index)?;
    check_tail(owner, &slots[0], &slots[1])
}

pub(crate) fn runnable(owner: &Identity) -> R<State> {
    let state = read(owner)?;
    if !state.ready() || Key::existing(false)?.display()? != state.current()?.version() {
        return Err(recovery());
    }
    Ok(state)
}

pub(crate) fn guard(owner: &Identity) -> R<()> {
    runnable(owner).map(drop)
}

#[cfg(all(test, ref_setup_fixture))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SlotFault {
    Write,
    Sync,
    Reread,
}

#[cfg(all(test, ref_setup_fixture))]
std::thread_local! {
    static NEXT_FAULT: std::cell::Cell<Option<SlotFault>> = const { std::cell::Cell::new(None) };
}

#[cfg(all(test, ref_setup_fixture))]
impl SlotFault {
    pub(super) fn arm(self) {
        assert!(NEXT_FAULT.replace(Some(self)).is_none());
    }

    fn fail(self) -> R<()> {
        if NEXT_FAULT.get() == Some(self) {
            NEXT_FAULT.set(None);
            return Err(MaintenanceError::new(ErrorKind::Io, "state"));
        }
        Ok(())
    }
}

fn write_slot(mut file: &File, bytes: &[u8], id: Id, index: usize) -> R<()> {
    file.seek(SeekFrom::Start(0))?;
    #[cfg(all(test, ref_setup_fixture))]
    SlotFault::Write.fail()?;
    file.write_all(bytes)?;
    #[cfg(all(test, ref_setup_fixture))]
    SlotFault::Sync.fail()?;
    file.sync_all()?;
    #[cfg(all(test, ref_setup_fixture))]
    SlotFault::Reread.fail()?;
    let got = read_slot(file, id, index)?.ok_or_else(recovery)?;
    if frame(&got)? != bytes {
        return Err(recovery());
    }
    Ok(())
}

pub(crate) fn create_slot(control: &Node, install: Id, index: usize) -> R<FileId> {
    let node = fs::create(control, &format!("owner.{index}"), false)?;
    let mut file = node.file();
    let mut initial = State::initial(install);
    initial.seq = index as u64 + 1;
    // Reserve space for the largest rollback decision before publishing anything.
    for _ in 0..SLOT_BYTES / 65536 {
        file.write_all(&[0; 65536])?;
    }
    write_slot(file, &frame(&initial)?, install, index)?;
    Ok(node.id())
}

pub(crate) fn load(root: &Locked) -> R<State> {
    root.recheck()?;
    read(&root.owner)
}

fn advance(state: &mut State, active: &State) -> R<Vec<u8>> {
    state.seq = state.seq.checked_add(1).ok_or_else(recovery)?;
    state.validate().map_err(|_| recovery())?;
    state.follows(active)?;
    frame(state)
}

pub(crate) fn persist(root: &Locked, state: &mut State) -> R<()> {
    let active = load(root)?;
    let index = (active.seq % 2) as usize;
    let bytes = advance(state, &active)?;
    let node = slot(&root.owner, index, Mode::SlotWrite)?;
    // An uncertain commit is never converted into a rollback in this process.
    root.poisoned.store(true, Ordering::Release);
    write_slot(node.file(), &bytes, state.install_id, index)?;
    root.poisoned.store(false, Ordering::Release);
    Ok(())
}

pub(crate) fn resync(root: &Locked) -> R<State> {
    let state = load(root)?;
    let index = ((state.seq - 1) % 2) as usize;
    let active = slot(&root.owner, index, Mode::SlotWrite)?;
    root.poisoned.store(true, Ordering::Release);
    active.file().sync_all()?;
    drop(active);
    if read(&root.owner)? != state {
        return Err(recovery());
    }
    root.poisoned.store(false, Ordering::Release);
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: Id = Id([0x11; 16]);

    fn state(seq: u64) -> State {
        let mut state = State::initial(ID);
        state.seq = seq;
        state
    }

    #[test]
    fn guard_vectors() {
        let body = br#"{"seq":1,"installId":"11111111111111111111111111111111","phase":"Installing","current":null,"pending":null,"last":null,"cache":null,"garbage":null,"entryOpen":false,"removal":null}"#;
        let encoded = frame(&state(1)).unwrap();
        assert_eq!(&encoded[..8], b"REFOWN01");
        assert_eq!(&encoded[8..12], &1u32.to_le_bytes());
        assert_eq!(&encoded[12..16], &1u32.to_le_bytes());
        assert_eq!(&encoded[16..24], &1u64.to_le_bytes());
        assert_eq!(encoded[24..40], ID.0);
        assert_eq!(encoded[40..44], (body.len() as u32).to_le_bytes());
        assert_eq!(encoded[44..48], [0; 4]);
        assert_eq!(&encoded[48..48 + body.len()], body);
        let end = encoded.len() - 32;
        assert_eq!(encoded[end..], Sha256::digest(&encoded[..end])[..]);
        assert_eq!(decode(&encoded, ID, 0).unwrap().unwrap().seq, 1);
        assert!(decode(&encoded, ID, 1).is_err());
        assert!(decode(&encoded, Id([2; 16]), 0).is_err());
        assert_eq!(select(Some(state(1)), Some(state(2))).unwrap().seq, 2);
        assert!(select(Some(state(3)), Some(state(2))).is_err());
        assert!(select(Some(state(1)), Some(state(4))).is_err());
        assert!(select(None, None).is_err());
        assert!(select(Some(state(1)), None).is_err());
        assert!(select(None, Some(state(2))).is_err());
        let mut abc = encoded[..HEADER].to_vec();
        abc[40..44].copy_from_slice(&3u32.to_le_bytes());
        abc.extend(b"abc");
        let checksum = Sha256::digest(&abc);
        abc.extend(checksum);
        assert!(decode(&abc, ID, 0).is_err());
    }

    #[test]
    fn interrupt_each_boundary() {
        let bytes = frame(&state(2)).unwrap();
        for at in 0..bytes.len() {
            assert!(decode(&bytes[..at], ID, 1).unwrap().is_none());
            let mut torn = bytes.clone();
            torn[at] ^= 1;
            assert!(decode(&torn, ID, 1).unwrap().is_none());
            assert!(select(Some(state(1)), decode(&torn, ID, 1).unwrap()).is_err());
            let mut older = frame(&state(1)).unwrap();
            older[at] ^= 1;
            assert!(select(decode(&older, ID, 0).unwrap(), Some(state(2))).is_err());
        }
        let mut lie = bytes[..bytes.len() - 32].to_vec();
        lie[12] = Phase::Ready as u8;
        let sum = Sha256::digest(&lie);
        lie.extend(sum);
        assert!(decode(&lie, ID, 1).is_err());
    }

    #[test]
    fn reject_duplicate_keys() {
        let body = serde_json::to_string(&state(1)).unwrap();
        let broken = body.replacen("{", "{\"seq\":2,", 1);
        assert!(serde_json::from_str::<State>(&broken).is_err());
    }
}
