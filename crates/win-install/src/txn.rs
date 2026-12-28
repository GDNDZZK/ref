//! Journaled, same-volume transitions. Only a prepared intent permits touching product paths.
use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::*;
use entries::{EntryAction, entries};
use fs::Rel;
use package::Package;
use store::{Phase, State, display, load, persist};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    Committed,
    RolledBack,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Outcome {
    pub tx_id: Id,
    pub decision: Decision,
    pub from_version: String,
    pub to_version: String,
    pub failure: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileRec {
    id: FileId,
    bytes: u64,
    sha256: Digest,
}

impl FileRec {
    fn from_node(node: &Node) -> R<Self> {
        ensure(!node.is_dir())?;
        Ok(Self {
            id: node.id(),
            bytes: node.file().metadata()?.len(),
            sha256: digest(node.file())?,
        })
    }

    fn matches(&self, node: &Node) -> R<bool> {
        Ok(!node.is_dir() && node.id() == self.id
            && node.file().metadata()?.len() == self.bytes && digest(node.file())? == self.sha256)
    }
}

/// Only newly created directories enter the manifest. No original or shared directories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Item {
    Dir(FileId),
    File(FileRec),
}

impl Item {
    fn id(&self) -> FileId {
        match self {
            Item::Dir(id) => *id,
            Item::File(file) => file.id,
        }
    }

    fn matches(&self, node: &Node) -> R<bool> {
        match self {
            Item::Dir(id) => Ok(node.is_dir() && node.id() == *id),
            Item::File(file) => file.matches(node),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Manifest {
    generation: u64,
    spec: PackageSpec,
    items: BTreeMap<Rel, Item>,
}

impl Manifest {
    fn version(&self) -> &str {
        &self.spec.display_version
    }

    fn validate(&self) -> R<()> {
        self.spec.validate()?;
        let mut ids = HashSet::new();
        fs::validate_tree(
            self.items.iter().filter_map(|(p, i)| matches!(i, Item::File(_)).then_some(p)),
            self.items.iter().filter_map(|(p, i)| matches!(i, Item::Dir(_)).then_some(p)),
        )?;
        ensure(self.spec.target == TARGET && self.generation > 0
            && self.items.len() <= package::MAX_ENTRIES)?;
        for (path, item) in &self.items {
            ensure(ids.insert(item.id()))?;
            for ancestor in parents(path) {
                ensure(matches!(self.items.get(&fs::parse_rel(ancestor)?), Some(Item::Dir(_))))?;
            }
        }
        for exe in ENTRIES {
            ensure(matches!(self.items.get(&fs::parse_rel(exe)?), Some(Item::File(_))))?;
        }
        Ok(())
    }
}

const ENTRIES: [&str; 4] = ["ref.exe", "ref-web.exe", "ref-server.exe", "ref-gui.exe"];

/// `new` and `old` contain only numbered slots, never an unpacked directory tree.
/// An op's immutable index is its slot in both areas. Original absences are explicit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Op {
    path: Rel,
    before: Option<Item>,
    after: Option<Item>,
    absent: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Txn {
    pub tx_id: Id,
    generation: u64,
    spec: PackageSpec,
    old_display: String,
    directory: Option<FileId>,
    archive: Option<FileRec>,
    updater: Option<FileRec>,
    new: Option<FileId>,
    old: Option<FileId>,
    candidate: Option<Manifest>,
    ops: Vec<Op>,
}

impl Txn {
    fn path(&self, root: &Locked) -> PathBuf {
        root.work.path().join(self.tx_id.to_string())
    }

    fn directory(&self, root: &Locked) -> R<Node> {
        let node = required(&self.path(root), Mode::Read)?;
        root.owner.check(&node, self.directory.ok_or_else(recovery)?, true)?;
        Ok(node)
    }

    fn area(&self, root: &Locked, new: bool) -> R<Node> {
        let dir = self.directory(root)?;
        let (name, id) = if new { ("new", self.new) } else { ("old", self.old) };
        let area = required(&dir.path().join(name), Mode::Read)?;
        root.owner.check(&area, id.ok_or_else(recovery)?, true)?;
        Ok(area)
    }

    fn outcome(&self, decision: Decision, failure: Option<String>) -> Outcome {
        Outcome {
            tx_id: self.tx_id, decision, from_version: self.old_display.clone(),
            to_version: self.spec.display_version.clone(), failure,
        }
    }
}

impl State {
    pub(crate) fn validate(&self) -> R<()> {
        if let Some(m) = &self.current {
            m.validate()?;
        }
        let mut ids = HashSet::new();
        for tx in [&self.pending, &self.garbage, &self.cache].into_iter().flatten() {
            ensure(ids.insert(tx.tx_id) && tx.spec.target == TARGET)?;
            tx.spec.validate()?;
            if let Some(m) = &tx.candidate {
                m.validate()?;
                ensure(m.spec == tx.spec && tx.generation.checked_add(1) == Some(m.generation))?;
            }
            let mut paths = BTreeSet::new();
            for op in &tx.ops {
                ensure(paths.insert(op.path.clone()) && (op.before.is_some() || op.after.is_some())
                    && (!op.absent || op.after.is_none()))?;
            }
        }
        match self.phase {
            Phase::Installing => ensure(self.current.is_none()),
            Phase::Preparing => ensure(self.current.is_some() && self.pending.is_some()),
            Phase::Prepared => {
                let tx = self.pending.as_ref().ok_or_else(recovery)?;
                ensure(tx.candidate.is_some() && tx.old.is_some() && tx.new.is_some()
                    && self.current.as_ref().map_or(0, |m| m.generation) == tx.generation)
            }
            Phase::Committed | Phase::RolledBack => ensure(self.garbage.is_some()
                && self.pending.is_none() && self.last.is_some()),
            Phase::Ready => ensure(self.current.is_some() && self.pending.is_none()),
            Phase::Removing | Phase::RemovedPayload => ensure(self.pending.is_none()
                && self.garbage.is_none() && self.cache.is_none()),
        }
    }
}

fn parents(path: &Rel) -> impl Iterator<Item = &str> {
    path.as_str().match_indices('/').map(move |(i, _)| &path.as_str()[..i])
}

fn conflict(path: &Rel) -> MaintenanceError {
    MaintenanceError::new(ErrorKind::Conflict, "move conflicting item aside and retry").at(path)
}

/// Every intermediate component must be an actual owned directory with its original ID.
/// Opening the next node pins the full chain before releasing the previous capability.
fn parent(root: &Locked, m: &Manifest, path: &Rel) -> R<Option<Node>> {
    let mut parent = required(root.app.path(), Mode::Read)?;
    for prefix in parents(path) {
        let rel = fs::parse_rel(prefix)?;
        let Some(Item::Dir(id)) = m.items.get(&rel) else { return Err(conflict(&rel)) };
        let leaf = prefix.rsplit('/').next().unwrap();
        let Some(next) = fs::open(&parent.path().join(leaf), Mode::Read).map_err(|e| e.at(&rel))? else {
            return Ok(None);
        };
        if !next.is_dir() || next.id() != *id {
            return Err(conflict(&rel));
        }
        parent = next;
    }
    Ok(Some(parent))
}

fn name(path: &Rel) -> &str {
    path.as_str().rsplit('/').next().unwrap()
}

fn product(root: &Locked, m: &Manifest, path: &Rel, mode: Mode) -> R<Option<Node>> {
    let Some(parent) = parent(root, m, path)? else { return Ok(None) };
    fs::open(&parent.path().join(name(path)), mode).map_err(|e| e.at(path))
}

fn verified(node: Option<Node>, item: &Item, path: &Rel) -> R<Node> {
    if let Some(n) = node && item.matches(&n)? {
        return Ok(n);
    }
    Err(conflict(path))
}

fn verify_tree(root: &Locked, m: &Manifest, ops: &[Op], forward: bool) -> R<()> {
    for (path, item) in &m.items {
        let actual = product(root, m, path, Mode::Read)?;
        if !forward && ops.iter().any(|op| op.path == *path && op.absent) {
            if actual.is_some() {
                return Err(conflict(path));
            }
        } else {
            verified(actual, item, path)?;
        }
    }
    for op in ops {
        let expected = if forward { &op.after } else { &op.before };
        if expected.is_none() && (matches!(op.before, Some(Item::File(_))) || !forward)
            && fs::open(&root.app.path().join(op.path.as_str()), Mode::Read)?.is_some() {
            return Err(conflict(&op.path));
        }
    }
    Ok(())
}

/// Union of two signed-off manifests, not an enumeration of the installation directory.
fn plan(old: Option<&Manifest>, new: &Manifest) -> R<Vec<Op>> {
    let empty = BTreeMap::new();
    let before = old.map_or(&empty, |m| &m.items);
    let paths: BTreeSet<_> = before.keys().chain(new.items.keys()).collect();
    let mut names = HashSet::new();
    let mut result = Vec::new();
    for path in paths {
        if !names.insert(path.as_str().to_uppercase()) {
            return Err(conflict(path));
        }
        let prior = before.get(path);
        let next = new.items.get(path);
        if prior == next {
            continue;
        }
        if prior.is_some() && next.is_some()
            && !matches!((prior, next), (Some(Item::File(_)), Some(Item::File(_)))) {
            return Err(conflict(path));
        }
        result.push(Op { path: path.clone(), before: prior.cloned(), after: next.cloned(), absent: false });
    }
    Ok(result)
}

fn diff(root: &Locked, old: Option<&Manifest>, new: &Manifest) -> R<Vec<Op>> {
    let mut ops = plan(old, new)?;
    if let Some(m) = old {
        for (path, item) in &m.items {
            let node = product(root, m, path, Mode::Read)?;
            if node.is_none() && !new.items.contains_key(path) {
                let op = ops.iter_mut().find(|op| op.path == *path).ok_or_else(recovery)?;
                op.absent = true;
            } else {
                verified(node, item, path)?;
            }
        }
    }
    for op in &ops {
        if op.before.is_none() && product(root, new, &op.path, Mode::Read)?.is_some() {
            return Err(conflict(&op.path));
        }
    }
    Ok(ops)
}

pub fn current_version(owner: &Identity) -> R<String> {
    let state = store::read(owner, false)?;
    let version = state.current()?.version();
    ensure(store::Key::existing(false)?.display()? == version)?;
    Ok(version.into())
}

pub fn last(owner: &Identity) -> R<Option<Outcome>> {
    ensure(identity(&owner.app)? == *owner)?;
    store::guard(owner)?;
    Ok(store::read(owner, false)?.last)
}

pub struct Workspace {
    pub tx_id: Id,
    pub generation: u64,
    pub archive: File,
    pub cached: bool,
    node: Node,
}

fn next_workspace(root: &Locked, state: &mut State, spec: &PackageSpec) -> R<Workspace> {
    spec.validate()?;
    ensure(spec.target == root.owner.target)?;
    let generation = state.current.as_ref().map_or(0, |m| m.generation);
    let old_display = state.current.as_ref().map_or_else(|| spec.display_version.clone(), |m| m.version().into());
    display(root, &old_display, None, true)?;
    ensure(generation == 0 || spec.display_version != old_display)?;
    let cached = state.cache.is_some();
    let mut tx = state.cache.take().unwrap_or_else(|| Txn {
        tx_id: Id(rand::random()), generation, spec: spec.clone(), old_display,
        directory: None, archive: None, updater: None, new: None, old: None,
        candidate: None, ops: Vec::new(),
    });
    ensure(tx.spec == *spec && tx.generation == generation)?;
    let tx_id = tx.tx_id;
    state.phase = if generation == 0 { Phase::Installing } else { Phase::Preparing };
    state.pending = Some(tx.clone());
    persist(root, state)?;
    let result = (|| {
        let node = if cached {
            let dir = tx.directory(root)?;
            let zip = required(&dir.path().join("package.zip"), Mode::Read)?;
            ensure(tx.archive.as_ref().ok_or_else(recovery)?.matches(&zip)?)?;
            zip
        } else {
            let dir = fs::create(&root.work, &tx_id.to_string(), true)?;
            tx.directory = Some(dir.id());
            drop(dir);
            state.pending = Some(tx.clone());
            persist(root, state)?;
            let dir = tx.directory(root)?;
            let zip = fs::create(&dir, "package.zip", false)?;
            tx.archive = Some(FileRec::from_node(&zip)?);
            state.pending = Some(tx);
            persist(root, state)?;
            zip
        };
        let mut archive = node.file().try_clone()?;
        archive.rewind()?;
        Ok(Workspace { tx_id, generation, archive, cached, node })
    })();
    if result.is_err() && generation > 0 {
        abort(root, tx_id)?;
    }
    result
}

pub fn begin(root: &Locked, spec: &PackageSpec) -> R<Workspace> {
    let mut state = load(root)?;
    ensure(state.phase == Phase::Ready)?;
    if state.garbage.is_some() {
        collect(root)?;
        state = load(root)?;
        if state.garbage.is_some() { return Err(recovery()) }
    }
    if state.cache.as_ref().is_some_and(|tx| tx.spec != *spec) {
        evict_cache(root, &mut state)?;
    }
    next_workspace(root, &mut state, spec)
}

fn inspect_work(root: &Locked, state: &mut State, work: &Workspace) -> R<Package> {
    let mut tx = state.pending(work.tx_id)?.clone();
    ensure(matches!(state.phase, Phase::Preparing | Phase::Installing)
        && tx.archive.as_ref().ok_or_else(recovery)?.id == work.node.id()
        && work.generation == tx.generation && tx.candidate.is_none())?;
    let file = work.node.file();
    if !work.cached {
        file.sync_all()?;
    }
    if file.metadata()?.len() > package::MAX_ARCHIVE_BYTES {
        return Err(MaintenanceError::new(ErrorKind::InvalidPackage, "archive"));
    }
    // Record an incomplete or corrupt download by its actual digest before rejecting it.
    tx.archive = Some(FileRec::from_node(&work.node)?);
    state.pending = Some(tx.clone());
    persist(root, state)?;
    package::inspect(file, &tx.spec)
}

pub fn cache(root: &Locked, work: Workspace) -> R<()> {
    let mut state = load(root)?;
    ensure(state.phase == Phase::Preparing)?;
    inspect_work(root, &mut state, &work)?;
    state.phase = Phase::Ready;
    state.cache = state.pending.take();
    persist(root, &mut state)
}

fn stage_bytes(package_bytes: u64, current: Option<&Manifest>) -> R<u64> {
    let helper = match current {
        None => 0,
        Some(m) => match m.items.get(&fs::parse_rel("ref-server.exe")?) {
            Some(Item::File(f)) => f.bytes,
            _ => return Err(recovery()),
        },
    };
    package_bytes.checked_add(helper).ok_or_else(recovery)
}

fn budget(pkg: &Package, prior: Option<&Manifest>) -> R<u64> {
    // Simulate even unchanged items as replacements. Max-width numeric IDs dominate
    // any subsequently observed ID. The rollback state includes both complete trees.
    let wide = FileId { volume: u64::MAX, id: [u8::MAX; 16] };
    let placeholder = FileRec { id: wide, bytes: u64::MAX, sha256: Digest([0; 32]) };
    let mut items = BTreeMap::new();
    for dir in &pkg.dirs { items.insert(dir.clone(), Item::Dir(wide)); }
    for f in &pkg.files { items.insert(f.path.clone(), Item::File(placeholder.clone())); }
    let candidate = Manifest { generation: u64::MAX, spec: pkg.spec.clone(), items };
    let mut paths: BTreeSet<_> = candidate.items.keys().collect();
    if let Some(old) = prior { paths.extend(old.items.keys()); }
    let ops = paths.into_iter().map(|path| Op {
        path: path.clone(), before: prior.and_then(|m| m.items.get(path)).cloned(),
        after: candidate.items.get(path).cloned(), absent: false,
    }).collect();
    let mut upper = State::initial(Id([0; 16]));
    upper.seq = u64::MAX;
    upper.current = prior.cloned();
    upper.pending = Some(Txn {
        tx_id: Id([0; 16]), generation: u64::MAX, spec: pkg.spec.clone(),
        old_display: prior.map_or(pkg.spec.display_version.as_str(), Manifest::version).into(),
        directory: Some(wide), new: Some(wide), old: Some(wide),
        archive: Some(placeholder.clone()), updater: Some(placeholder),
        candidate: Some(candidate), ops,
    });
    store::check_budget(&upper)?;
    stage_bytes(pkg.files.iter().map(|f| f.bytes).sum(), prior)
}

fn stage(root: &Locked, state: &mut State, work: &Workspace, pkg: &Package) -> R<Txn> {
    let mut tx = state.pending(work.tx_id)?.clone();
    let dir = tx.directory(root)?;
    let required_bytes = budget(pkg, state.current.as_ref())?;
    if fs::free_space(&dir)? < required_bytes {
        return Err(MaintenanceError::new(ErrorKind::Capacity, "work"));
    }
    tx.new = Some(fs::create(&dir, "new", true)?.id());
    tx.old = Some(fs::create(&dir, "old", true)?.id());
    state.pending = Some(tx.clone());
    persist(root, state)?;
    let area = tx.area(root, true)?;
    let mut items = BTreeMap::new();
    // Determine the slot index before creating it. Skipped files retain their original IDs.
    let mut all = BTreeMap::new();
    for path in &pkg.dirs {
        all.insert(path.clone(), None);
    }
    for file in &pkg.files {
        all.insert(file.path.clone(), Some(file));
    }
    let mut paths: BTreeSet<_> = all.keys().cloned().collect();
    if let Some(old) = &state.current {
        paths.extend(old.items.keys().cloned());
    }
    for path in paths {
        let prior = state.current.as_ref().and_then(|m| m.items.get(&path));
        let incoming = all.get(&path);
        if let (Some(item), Some(file)) = (prior, incoming) {
            let unchanged = match (item, file) {
                (Item::Dir(_), None) => true,
                (Item::File(a), Some(b)) => a.bytes == b.bytes && a.sha256 == b.sha256,
                _ => return Err(conflict(&path)),
            };
            if unchanged {
                items.insert(path, item.clone());
                continue;
            }
        }
        let index = tx.ops.len();
        let after = if let Some(incoming) = incoming {
            let node = fs::create(&area, &index.to_string(), incoming.is_none())?;
            let item = if let Some(file) = incoming {
                let mut out = node.file();
                file.extract(work.node.file(), &mut out)?;
                out.sync_all()?;
                let actual = FileRec::from_node(&node)?;
                ensure(file.bytes == actual.bytes && file.sha256 == actual.sha256)?;
                Item::File(actual)
            } else {
                Item::Dir(node.id())
            };
            items.insert(path.clone(), item.clone());
            Some(item)
        } else {
            None
        };
        tx.ops.push(Op { path, before: prior.cloned(), after, absent: false });
        if tx.ops.len() % 64 == 0 {
            state.pending = Some(tx.clone());
            persist(root, state)?;
        }
    }
    state.pending = Some(tx.clone());
    persist(root, state)?;
    let new = Manifest {
        generation: tx.generation.checked_add(1).ok_or_else(recovery)?,
        spec: tx.spec.clone(), items,
    };
    new.validate()?;
    let ops = diff(root, state.current.as_ref(), &new)?;
    ensure(ops.iter().zip(&tx.ops).all(|(a, b)| a.path == b.path && a.after == b.after)
        && ops.len() == tx.ops.len())?;
    tx.ops = ops;
    tx.candidate = Some(new);
    display(root, &tx.old_display, None, true)?;
    Ok(tx)
}

pub fn prepare(root: &Locked, work: Workspace) -> R<PathBuf> {
    let mut state = load(root)?;
    ensure(state.phase == Phase::Preparing)?;
    let pkg = inspect_work(root, &mut state, &work)?;
    let mut tx = stage(root, &mut state, &work, &pkg)?;
    let old = state.current()?;
    let path = fs::parse_rel("ref-server.exe")?;
    let Some(Item::File(expected)) = old.items.get(&path) else { return Err(recovery()) };
    let server = product(root, old, &path, Mode::Read)?.ok_or_else(recovery)?;
    ensure(expected.matches(&server)?)?;
    let dir = tx.directory(root)?;
    let updater = fs::create(&dir, "updater.exe", false)?;
    let mut from = server.file();
    from.rewind()?;
    io::copy(&mut from, &mut updater.file())?;
    updater.file().sync_all()?;
    let copy = FileRec::from_node(&updater)?;
    ensure(copy.sha256 == expected.sha256 && copy.bytes == expected.bytes)?;
    tx.updater = Some(copy);
    state.pending = Some(tx);
    persist(root, &mut state)?;
    Ok(updater.path().to_path_buf())
}

pub(crate) fn verify_helper(root: &Locked, id: Id) -> R<()> {
    let state = load(root)?;
    let tx = state.pending(id)?;
    ensure(state.phase == Phase::Preparing && tx.generation == state.current()?.generation
        && tx.candidate.is_some())?;
    let dir = tx.directory(root)?;
    let updater = required(&dir.path().join("updater.exe"), Mode::Read)?;
    let zip = required(&dir.path().join("package.zip"), Mode::Read)?;
    let copy = tx.updater.as_ref().ok_or_else(recovery)?;
    let archive = tx.archive.as_ref().ok_or_else(recovery)?;
    let server = fs::parse_rel("ref-server.exe")?;
    let Some(Item::File(expected)) = state.current()?.items.get(&server) else { return Err(recovery()) };
    ensure(copy.sha256 == expected.sha256 && copy.matches(&updater)?
        && archive.sha256 == tx.spec.archive_sha256 && archive.matches(&zip)?)
}

pub fn validate(root: &Locked, id: Id, generation: u64, sha: Digest) -> R<()> {
    let state = load(root)?;
    let tx = state.pending(id)?;
    ensure(state.phase == Phase::Preparing && state.current()?.generation == generation
        && tx.generation == generation && tx.spec.archive_sha256 == sha && tx.candidate.is_some())
}

fn positions(ops: &[Op], install: bool) -> Vec<usize> {
    let mut indices: Vec<_> = (0..ops.len()).filter(|&i| {
        if install { ops[i].after.is_some() } else {
            !ops[i].absent && matches!(ops[i].before, Some(Item::File(_)))
        }
    }).collect();
    indices.sort_by_key(|&i| {
        let op = &ops[i];
        let entry = ENTRIES.contains(&op.path.as_str());
        if !install {
            return u8::from(!entry);
        }
        if matches!(op.after, Some(Item::Dir(_))) { 0 } else if entry { 2 } else { 1 }
    });
    indices
}

fn slot(area: &Node, index: usize, mode: Mode) -> R<Option<Node>> {
    fs::open(&area.path().join(index.to_string()), mode)
}

fn move_item(node: Node, target: &Node, name: &str, item: &Item, path: &Rel) -> R<()> {
    if node.is_dir() && !node.empty()? {
        return Err(conflict(path));
    }
    let moved = fs::move_new(node, target, name).map_err(|e| e.at(path))?;
    verified(Some(moved), item, path)?;
    Ok(())
}

fn switch(root: &Locked, state: &State, tx: &Txn) -> R<()> {
    let new = tx.candidate.as_ref().ok_or_else(recovery)?;
    let old_area = tx.area(root, false)?;
    let new_area = tx.area(root, true)?;
    for i in positions(&tx.ops, false) {
        let op = &tx.ops[i];
        let item = op.before.as_ref().ok_or_else(recovery)?;
        let node = verified(product(root, state.current()?, &op.path, Mode::Modify)?, item, &op.path)?;
        move_item(node, &old_area, &i.to_string(), item, &op.path)?;
    }
    for i in positions(&tx.ops, true) {
        let op = &tx.ops[i];
        let item = op.after.as_ref().ok_or_else(recovery)?;
        let target = parent(root, new, &op.path)?.ok_or_else(recovery)?;
        let node = verified(slot(&new_area, i, Mode::Modify)?, item, &op.path)?;
        move_item(node, &target, name(&op.path), item, &op.path)?;
    }
    verify_tree(root, new, &tx.ops, true)?;
    for i in positions(&tx.ops, false) {
        let op = &tx.ops[i];
        verified(slot(&old_area, i, Mode::Read)?, op.before.as_ref().ok_or_else(recovery)?, &op.path)?;
    }
    // Recheck O immediately before the one permitted registry transition.
    display(root, &tx.old_display, None, true)?;
    display(root, new.version(), Some(&tx.old_display), true)
}

/// The last valid snapshot is still Prepared. A present file is never removed to clear
/// a collision: each transfer requires exactly one known source and an absent destination.
fn rollback(root: &Locked, state: &mut State, failure: String) -> R<Outcome> {
    ensure(state.phase == Phase::Prepared && root.run.is_some())?;
    let tx = state.pending.as_ref().ok_or_else(recovery)?;
    let new = tx.candidate.as_ref().ok_or_else(recovery)?;
    let new_area = tx.area(root, true)?;
    let old_area = tx.area(root, false)?;
    for i in positions(&tx.ops, true).into_iter().rev() {
        let op = &tx.ops[i];
        let item = op.after.as_ref().ok_or_else(recovery)?;
        let actual = product(root, new, &op.path, Mode::Modify)?;
        if let Some(staged) = slot(&new_area, i, Mode::Read)? {
            verified(Some(staged), item, &op.path)?;
            if let Some(actual) = actual {
                verified(Some(actual), op.before.as_ref().ok_or_else(recovery)?, &op.path)?;
            }
        } else {
            let node = verified(actual, item, &op.path)?;
            move_item(node, &new_area, &i.to_string(), item, &op.path)?;
        }
    }
    for i in positions(&tx.ops, false).into_iter().rev() {
        let op = &tx.ops[i];
        let item = op.before.as_ref().ok_or_else(recovery)?;
        if let Some(backup) = slot(&old_area, i, Mode::Modify)? {
            let target = parent(root, state.current()?, &op.path)?.ok_or_else(recovery)?;
            let node = verified(Some(backup), item, &op.path)?;
            move_item(node, &target, name(&op.path), item, &op.path)?;
        } else {
            verified(product(root, state.current()?, &op.path, Mode::Read)?, item, &op.path)?;
        }
    }
    if let Some(m) = &state.current {
        verify_tree(root, m, &tx.ops, false)?;
    } else if !fs::only_children(&root.app, &[CONTROL])? {
        return Err(recovery());
    }
    display(root, &tx.old_display, Some(new.version()), true)?;
    let outcome = tx.outcome(Decision::RolledBack, Some(failure));
    decide(root, state, outcome)
}

fn verify_decision(root: &Locked, state: &State) -> R<()> {
    let tx = state.garbage.as_ref().ok_or_else(recovery)?;
    let last = state.last.as_ref().ok_or_else(recovery)?;
    ensure(tx.tx_id == last.tx_id)?;
    let committed = last.decision == Decision::Committed;
    if let Some(m) = &state.current {
        verify_tree(root, m, &tx.ops, committed)?;
    } else {
        ensure(!committed && fs::only_children(&root.app, &[CONTROL])?)?;
    }
    let (wanted, other) = if committed {
        (&last.to_version, &last.from_version)
    } else {
        (&last.from_version, &last.to_version)
    };
    display(root, wanted, Some(other), true)
}

fn complete(root: &Locked, state: &mut State) -> R<()> {
    verify_decision(root, state)?;
    state.phase = if state.current.is_some() { Phase::Ready } else { Phase::Installing };
    persist(root, state)?;
    // A still-running updater is expected to survive this pass. Its ledger is not discarded.
    collect_inner(root, state)?;
    Ok(())
}

fn decide(root: &Locked, state: &mut State, outcome: Outcome) -> R<Outcome> {
    let mut tx = state.pending.take().ok_or_else(recovery)?;
    if outcome.decision == Decision::Committed {
        state.current = Some(tx.candidate.take().ok_or_else(recovery)?);
        state.phase = Phase::Committed;
    } else {
        state.phase = Phase::RolledBack;
    }
    state.garbage = Some(tx);
    state.last = Some(outcome.clone());
    persist(root, state)?;
    let mut durable = load(root)?;
    complete(root, &mut durable)?;
    Ok(outcome)
}

fn check_intent(root: &Locked, state: &State, id: Id) -> R<()> {
    ensure(root.run.is_some() && matches!(state.phase, Phase::Preparing | Phase::Installing))?;
    let tx = state.pending(id)?;
    let new = tx.candidate.as_ref().ok_or_else(recovery)?;
    ensure(diff(root, state.current.as_ref(), new)? == tx.ops)?;
    let new_area = tx.area(root, true)?;
    let old_area = tx.area(root, false)?;
    ensure(old_area.empty()?)?;
    for i in positions(&tx.ops, true) {
        let op = &tx.ops[i];
        let item = op.after.as_ref().ok_or_else(recovery)?;
        verified(slot(&new_area, i, Mode::Read)?, item, &op.path)?;
    }
    display(root, &tx.old_display, None, true)
}

pub fn apply(root: &Locked, id: Id) -> R<Outcome> {
    let mut state = load(root)?;
    ensure(root.run.is_some())?;
    if let Err(e) = check_intent(root, &state, id) {
        if state.phase == Phase::Preparing && state.pending(id).is_ok() {
            abort(root, id)?;
        }
        return Err(e);
    }
    state.phase = Phase::Prepared;
    persist(root, &mut state)?;
    let tx = state.pending(id)?;
    if let Err(e) = switch(root, &state, tx) {
        return rollback(root, &mut state, e.to_string());
    }
    let outcome = tx.outcome(Decision::Committed, None);
    // Do not put this write in the catch/rollback region: it may already be durable.
    decide(root, &mut state, outcome)
}

pub fn abort(root: &Locked, id: Id) -> R<Outcome> {
    let mut state = load(root)?;
    ensure(state.phase == Phase::Preparing)?;
    let outcome = state.pending(id)?.outcome(Decision::Cancelled, Some("preparation interrupted".into()));
    state.last = Some(outcome.clone());
    state.garbage = state.pending.take();
    state.phase = Phase::Ready;
    persist(root, &mut state)?;
    collect_inner(root, &mut state)?;
    Ok(outcome)
}

#[derive(Clone, Debug)]
pub struct OwnedItem {
    pub tx_id: Id,
    pub name: String,
}

/// Absence is success; friction must not turn into a recursive delete.
fn reclaim(parent: &Node, name: &str, want: &Item) -> R<bool> {
    let path = parent.path().join(name);
    let Some(node) = fs::open(&path, Mode::Modify)? else { return Ok(true) };
    if !want.matches(&node)? || (node.is_dir() && !node.empty()?) {
        return Ok(false);
    }
    fs::remove(node)?;
    Ok(true)
}

fn clean_area(dir: &Node, tx: &Txn, new: bool) -> R<bool> {
    let (name, id) = if new { ("new", tx.new) } else { ("old", tx.old) };
    let Some(id) = id else { return Ok(true) };
    let Some(area) = fs::open(&dir.path().join(name), Mode::Read)? else { return Ok(true) };
    ensure(area.id() == id && area.is_dir())?;
    for (i, op) in tx.ops.iter().enumerate() {
        let item = if new { &op.after } else { &op.before };
        if let Some(item) = item && (new || (!op.absent && matches!(item, Item::File(_)))) {
            if !reclaim(&area, &i.to_string(), item)? { return Ok(false) }
        }
    }
    drop(area);
    reclaim(dir, name, &Item::Dir(id))
}

fn collect_inner(root: &Locked, state: &mut State) -> R<Vec<OwnedItem>> {
    let Some(tx) = &state.garbage else { return Ok(vec![]) };
    let mut left = Vec::new();
    let mut keep = |name: &str| left.push(OwnedItem { tx_id: tx.tx_id, name: name.into() });
    if state.last.as_ref().is_some_and(|o| o.tx_id == tx.tx_id && o.decision == Decision::Committed) {
        // Reconstruct the old parent IDs only for directories proven to have been created by us.
        let mut dirs = state.current()?.clone();
        for op in &tx.ops {
            if let Some(Item::Dir(id)) = op.before {
                dirs.items.insert(op.path.clone(), Item::Dir(id));
            }
        }
        for op in tx.ops.iter().rev() {
            if !op.absent && let Some(Item::Dir(id)) = op.before
                && let Some(parent) = parent(root, &dirs, &op.path)? {
                // An obsolete directory containing personal items is intentionally disowned.
                reclaim(&parent, name(&op.path), &Item::Dir(id))?;
            }
        }
    }
    if let Some(id) = tx.directory {
        if let Some(dir) = fs::open(&tx.path(root), Mode::Read)? {
            root.owner.check(&dir, id, true)?;
            for new in [true, false] {
                if !clean_area(&dir, tx, new)? { keep(if new { "new" } else { "old" }) }
            }
            if let Some(file) = &tx.archive
                && !reclaim(&dir, "package.zip", &Item::File(file.clone()))? {
                keep("package.zip");
            }
            if let Some(file) = &tx.updater {
                match reclaim(&dir, "updater.exe", &Item::File(file.clone())) {
                    Ok(true) => {}
                    Ok(false) => keep("updater.exe"),
                    Err(e) if matches!(e.code, Some(5 | 32 | 33)) => keep("updater.exe"),
                    Err(e) => return Err(e),
                }
            }
            drop(dir);
            if !reclaim(&root.work, &tx.tx_id.to_string(), &Item::Dir(id))? { keep("work") }
        }
    } else if fs::open(&tx.path(root), Mode::Read)?.is_some() {
        keep("work");
    }
    if left.is_empty() {
        state.garbage = None;
        persist(root, state)?;
    }
    Ok(left)
}

pub fn collect(root: &Locked) -> R<Vec<OwnedItem>> {
    let mut state = load(root)?;
    ensure(state.phase == Phase::Ready)?;
    if state.garbage.is_some() {
        // A prior process may have died before the last Ready flush returned.
        state = store::resync(root)?;
        ensure(state.phase == Phase::Ready)?;
    }
    collect_inner(root, &mut state)
}

fn evict_cache(root: &Locked, state: &mut State) -> R<()> {
    if state.cache.is_some() {
        ensure(state.garbage.is_none())?;
        state.garbage = state.cache.take();
        persist(root, state)?;
        if !collect_inner(root, state)?.is_empty() { return Err(recovery()) }
    }
    Ok(())
}

pub fn recover(root: &Locked) -> R<Outcome> {
    ensure(root.run.is_some())?;
    let mut state = store::resync(root)?;
    match state.phase {
        Phase::Preparing => return abort(root, state.pending.as_ref().ok_or_else(recovery)?.tx_id),
        Phase::Prepared => return rollback(root, &mut state, "interrupted before commit".into()),
        Phase::Committed | Phase::RolledBack => complete(root, &mut state)?,
        Phase::Ready => {
            let m = state.current()?;
            display(root, m.version(), None, false)?;
            if !collect_inner(root, &mut state)?.is_empty() { return Err(recovery()) }
        }
        Phase::Installing | Phase::Removing | Phase::RemovedPayload => return Err(recovery()),
    }
    state.last.ok_or_else(recovery)
}

fn remove_product(root: &Locked, m: &Manifest) -> R<u32> {
    let mut kept = 0;
    for (path, item) in m.items.iter().rev() {
        let result = (|| {
            let Some(parent) = parent(root, m, path)? else { return Ok(true) };
            reclaim(&parent, name(path), item)
        })();
        match result {
            Ok(true) => {}
            Ok(false) => kept += 1,
            Err(e) if matches!(e.kind, ErrorKind::UnsafePath | ErrorKind::Conflict) => kept += 1,
            Err(e) => return Err(e.at(path)),
        }
    }
    Ok(kept)
}

fn remove_plan(root: &Locked) -> R<()> {
    ensure(root.run.is_some())?;
    let state = store::resync(root)?;
    ensure(entries(root, EntryAction::Read)?.intent.is_none())?;
    match state.phase {
        Phase::Removing => return Ok(()),
        Phase::RemovedPayload => return Err(recovery()),
        Phase::Installing => {}
        _ => { recover(root)?; }
    }
    let mut state = load(root)?;
    if state.phase == Phase::Installing && state.pending.is_some() {
        ensure(state.current.is_none() && state.garbage.is_none())?;
        state.garbage = state.pending.take();
        persist(root, &mut state)?;
    }
    if !collect_inner(root, &mut state)?.is_empty() { return Err(recovery()) }
    evict_cache(root, &mut state)?;
    // The current generation is itself the immutable deletion set for this phase.
    state.phase = Phase::Removing;
    persist(root, &mut state)
}

fn remove_execute(root: &Locked) -> R<u32> {
    ensure(root.run.is_some())?;
    let mut state = store::resync(root)?;
    ensure(state.phase == Phase::Removing && entries(root, EntryAction::Read)?.intent.is_none())?;
    let mut kept = entries(root, EntryAction::Remove)?.kept;
    if let Some(m) = &state.current {
        kept += remove_product(root, m)?;
    }
    if !fs::only_children(&root.app, &[CONTROL])? { kept += 1 }
    root.recheck()?;
    state.phase = Phase::RemovedPayload;
    persist(root, &mut state)?;
    Ok(kept)
}

/// Keep the returned capability live through CreateProcess/READY.
pub fn pin_helper(root: &Locked, id: Id) -> R<impl Sized> {
    let state = load(root)?;
    ensure(state.phase == Phase::Preparing)?;
    let tx = state.pending(id)?;
    let dir = tx.directory(root)?;
    let node = required(&dir.path().join("updater.exe"), Mode::Read)?;
    ensure(tx.updater.as_ref().ok_or_else(recovery)?.matches(&node)?)?;
    Ok(node)
}

pub fn pin_entry(owner: &Identity, name: &str) -> R<impl Sized> {
    ensure(ENTRIES.contains(&name) && identity(&owner.app)? == *owner)?;
    let state = store::read(owner, false)?;
    ensure(state.phase == Phase::Ready)?;
    let path = fs::parse_rel(name)?;
    let item = state.current()?.items.get(&path).ok_or_else(recovery)?;
    let node = required(&owner.app.join(name), Mode::Read)?;
    ensure(node.ancestor(&owner.app) == Some(owner.directory) && item.matches(&node)?)?;
    Ok(node)
}

pub fn discard(root: &Locked, work: Workspace) -> R<Outcome> {
    let mut state = load(root)?;
    let id = work.tx_id;
    let mut tx = state.pending(id)?.clone();
    ensure(!work.cached && state.phase == Phase::Preparing && tx.candidate.is_none()
        && tx.archive.as_ref().ok_or_else(recovery)?.id == work.node.id())?;
    work.node.file().sync_all()?;
    tx.archive = Some(FileRec::from_node(&work.node)?);
    state.pending = Some(tx);
    persist(root, &mut state)?;
    drop(work);
    abort(root, id)
}

fn filename(path: &Path) -> R<&str> {
    path.file_name().and_then(|s| s.to_str()).ok_or_else(identity_error)
}

fn setup_app() -> R<PathBuf> {
    let exe = std::env::current_exe()?;
    let app = exe.ancestors().nth(2).ok_or_else(identity_error)?;
    ensure(exe == app.join(CONTROL).join(MAINT))?;
    check_app(app)?;
    Ok(app.into())
}

fn create_identity(app: &Node, uninstall: &Path, spec: &PackageSpec, created: bool) -> R<Identity> {
    let sid = fs::user_sid()?;
    let control = required(&app.path().join(CONTROL), Mode::Read)?;
    let bin = required(&control.path().join("bin"), Mode::Read)?;
    let maint = required(&control.path().join(MAINT), Mode::Read)?;
    let launcher = required(&control.path().join(LAUNCHER), Mode::Read)?;
    let (exe, dat) = uninstall_files(&control, uninstall, false).map_err(field("uninstaller"))?;
    ensure(fs::only_children(app, &[CONTROL])? && fs::only_children(&bin, &["ref.exe"])?
        && fs::only_children(&control, &[MAINT, "bin", filename(exe.path())?, filename(dat.path())?])?)?;
    let key = store::Key::existing(true)?;
    key.first(app.path(), uninstall, &spec.display_version)?;
    let install_id = Id(rand::random());
    let record = fs::create(&control, "identity.json", false)?;
    let writer = fs::create(&control, "writer.lock", false)?;
    let run = fs::create(&control, "run.lock", false)?;
    let work = fs::create(&control, "work", true)?;
    let owner = Identity {
        schema: 1, install_id, app_id: APP_ID.into(), sid, app: app.path().into(),
        target: spec.target.clone(), kind: "all".into(), created_app_dir: created,
        directory: app.id(), control: control.id(), bin: bin.id(), identity_file: record.id(),
        slots: [store::create_slot(&control, install_id, 0)?, store::create_slot(&control, install_id, 1)?],
        writer: writer.id(), run: run.id(), work: work.id(),
        entries: entries::initialize(&control, install_id)?,
        uninstaller: uninstall.into(), uninstall_id: exe.id(), uninstall_data: dat.id(),
        maint_sha256: digest(maint.file())?, launcher_sha256: digest(launcher.file())?,
        maintenance_id: maint.id(), launcher_id: launcher.id(),
    };
    let bytes = serde_json::to_vec(&owner).map_err(|_| identity_error())?;
    record.file().write_all(&bytes)?;
    record.file().sync_all()?;
    let sum = Digest(Sha256::digest(&bytes).into());
    ensure(digest(record.file())? == sum)?;
    key.bind_first(&owner, sum, &spec.display_version)?;
    Ok(owner)
}

#[derive(Serialize)]
struct BuildManifest<'a> {
    schema: u32,
    profile: &'static str,
    package: &'a Package,
}

fn manifest_bytes(pkg: &Package) -> R<Vec<u8>> {
    let profile = if cfg!(ref_setup_fixture) { "fixture" } else { "production" };
    serde_json::to_vec(&BuildManifest { schema: 1, profile, package: pkg })
        .map_err(|_| MaintenanceError::new(ErrorKind::InvalidPackage, "manifest"))
}

fn archive_digest(mut file: &File) -> R<Digest> {
    let len = file.metadata()?.len();
    let invalid = || MaintenanceError::new(ErrorKind::InvalidPackage, "archive");
    if !(1..=package::MAX_ARCHIVE_BYTES).contains(&len) { return Err(invalid()) }
    file.rewind()?;
    let mut hash = Sha256::new();
    if io::copy(&mut file.take(len), &mut hash)? != len { return Err(invalid()) }
    Ok(Digest(hash.finalize().into()))
}

pub fn write_manifest(archive: &Path, out: &Path, target: String, tag: String, version: String) -> R<()> {
    let source = required(archive, Mode::Read).map_err(field("archive"))?;
    let spec = PackageSpec {
        archive_name: filename(archive)?.into(), tag, target, display_version: version,
        archive_sha256: archive_digest(source.file())?,
    };
    let pkg = package::inspect(source.file(), &spec)?;
    budget(&pkg, None)?;
    let bytes = manifest_bytes(&pkg)?;
    let dir = required(out.parent().ok_or_else(identity_error)?, Mode::Read).map_err(field("manifest"))?;
    if !dir.empty()? { return Err(MaintenanceError::new(ErrorKind::Conflict, "manifest")) }
    let dest = fs::create(&dir, filename(out)?, false).map_err(field("manifest"))?;
    dest.file().write_all(&bytes)?;
    dest.file().sync_all()?;
    ensure(digest(dest.file())? == Digest(Sha256::digest(&bytes).into()))
}

fn init_from_setup(archive: &Path, manifest: &Path, uninstall: &Path, created: bool) -> R<Identity> {
    let invalid = || MaintenanceError::new(ErrorKind::InvalidPackage, "manifest");
    let app = required(&setup_app()?, Mode::Read)?;
    let input = required(manifest, Mode::Read).map_err(field("manifest"))?;
    let source = required(archive, Mode::Read).map_err(field("archive"))?;
    let mut bytes = Vec::new();
    input.file().take(store::SLOT_BYTES as u64).read_to_end(&mut bytes)?;
    if bytes.len() >= store::SLOT_BYTES { return Err(invalid()) }
    // Use only the spec as a hint. Recompute the entire manifest from the pinned ZIP,
    // then require byte equality (including schema, profile, all member digests and order).
    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let spec: PackageSpec = serde_json::from_value(json["package"]["spec"].clone()).map_err(|_| invalid())?;
    if spec.target != TARGET || spec.archive_name != filename(archive)? { return Err(invalid()) }
    let pkg = package::inspect(source.file(), &spec)?;
    if manifest_bytes(&pkg)? != bytes { return Err(invalid()) }
    let unpacked = budget(&pkg, None)?;
    if fs::free_space(&app)? < unpacked + source.file().metadata()?.len() + 2 * store::SLOT_BYTES as u64 {
        return Err(MaintenanceError::new(ErrorKind::Capacity, "app"));
    }
    let owner = create_identity(&app, uninstall, &spec, created)?;
    let root = lock(&owner, true)?;
    let mut state = load(&root)?;
    let mut work = next_workspace(&root, &mut state, &spec)?;
    let mut zip = source.file();
    zip.rewind()?;
    io::copy(&mut zip, &mut work.archive)?;
    let pkg = inspect_work(&root, &mut state, &work)?;
    let tx = stage(&root, &mut state, &work, &pkg)?;
    let id = tx.tx_id;
    state.pending = Some(tx);
    persist(&root, &mut state)?;
    drop(work);
    ensure(fs::only_children(&root.app, &[CONTROL])?)?;
    if apply(&root, id)?.decision != Decision::Committed { return Err(recovery()) }
    Ok(owner)
}

/// Once the first dynamic receipt goes away there is intentionally no more automatic retry.
fn finish_removed(root: Locked) -> R<u32> {
    ensure(load(&root)?.phase == Phase::RemovedPayload && root.run.is_some())?;
    let owner = &root.owner;
    let record = owner.checked("identity.json", owner.identity_file, false, Mode::Modify)?;
    let bytes = serde_json::to_vec(owner).map_err(|_| identity_error())?;
    ensure(digest(record.file())? == Digest(Sha256::digest(&bytes).into()))?;
    let a = owner.checked("owner.0", owner.slots[0], false, Mode::Modify)?;
    let b = owner.checked("owner.1", owner.slots[1], false, Mode::Modify)?;
    store::check_tail(owner, &a, &b)?;
    entries::finish(&root)?;
    let Locked { work, control, writer, run, owner, .. } = root;
    let Writer::Original(writer) = writer else { return Err(recovery()) };
    drop(work);
    let kept = !reclaim(&control, "work", &Item::Dir(owner.work))?;
    fs::remove(a)?;
    fs::remove(b)?;
    fs::remove(run.ok_or_else(recovery)?)?;
    fs::remove(writer)?;
    fs::remove(record)?;
    Ok(u32::from(kept))
}

pub enum Action {
    Init { archive: PathBuf, manifest: PathBuf, uninstaller: PathBuf, created: bool },
    Plan { added: bool, existed: bool, sep: bool },
    Commit(bool),
    Shortcuts { desktop: bool, menu: bool },
    Read,
    Check,
    Recover,
    RemovePlan,
    RemoveExecute,
}

#[derive(Default, Debug)]
pub struct Report {
    pub id: Option<Id>,
    pub created: bool,
    pub added: bool,
    pub existed: bool,
    pub sep: bool,
    pub desktop: bool,
    pub menu: bool,
    pub kept: u32,
    pub pending: bool,
}

pub fn maintain(action: Action) -> R<Report> {
    let uninstalling = matches!(action, Action::Check | Action::RemovePlan | Action::RemoveExecute);
    let app = setup_app()?;
    fs::user_sid()?;
    let owner = if let Action::Init { archive, manifest, uninstaller, created } = &action {
        init_from_setup(archive, manifest, uninstaller, *created)?
    } else {
        read_identity(&app, uninstalling)?
    };
    let mut report = Report { id: Some(owner.install_id), created: owner.created_app_dir, ..Report::default() };
    if matches!(action, Action::Init { .. }) { return Ok(report) }
    let mut root = acquire(&owner, None, uninstalling)?;
    root.exclusive_run()?;
    let change = match action {
        Action::Check | Action::Read => EntryAction::Read,
        Action::Plan { added, existed, sep } => EntryAction::Plan(entries::EntryFlags { added, existed, sep }),
        Action::Commit(added) => EntryAction::Commit(added),
        Action::Shortcuts { desktop, menu } => EntryAction::Shortcuts { desktop, menu },
        Action::RemovePlan => {
            remove_plan(&root)?;
            EntryAction::Read
        }
        Action::RemoveExecute => {
            report.kept = remove_execute(&root)? + finish_removed(root)?;
            return Ok(report);
        }
        Action::Recover => {
            recover(&root)?;
            EntryAction::Read
        }
        Action::Init { .. } => return Err(identity_error()),
    };
    let state = store::read(&owner, true)?;
    if state.phase == Phase::RemovedPayload { return Err(recovery()) }
    if !matches!(change, EntryAction::Read) {
        let state = load(&root)?;
        ensure(state.phase == Phase::Ready && state.current()?.generation == 1
            && state.pending.is_none() && state.garbage.is_none())?;
    }
    let receipt = entries(&root, change)?;
    report.added = receipt.confirmed.added;
    report.existed = receipt.confirmed.existed;
    report.sep = receipt.confirmed.sep;
    report.desktop = receipt.desktop();
    report.menu = receipt.menu();
    report.pending = state.phase != Phase::Ready || state.garbage.is_some() || receipt.intent.is_some();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_id(n: u8) -> FileId {
        FileId { volume: 1, id: [n; 16] }
    }

    fn test_file(n: u8) -> Item {
        Item::File(FileRec { id: test_id(n), bytes: 1, sha256: Digest([n; 32]) })
    }

    fn manifest(entries: &[(&str, Item)]) -> Manifest {
        Manifest {
            generation: 1,
            spec: PackageSpec {
                target: TARGET.into(), tag: "v1.0.0".into(), display_version: "1.0.0".into(),
                archive_name: format!("ref-all-v1.0.0-{TARGET}.zip"), archive_sha256: Digest([0; 32]),
            },
            items: entries.iter().map(|(path, item)| (fs::parse_rel(path).unwrap(), item.clone())).collect(),
        }
    }

    #[test]
    fn plan_matrix() {
        let old = manifest(&[("keep", test_file(1)), ("ref.exe", test_file(2)), ("old", test_file(3))]);
        let new = manifest(&[
            ("keep", test_file(1)), ("ref.exe", test_file(4)),
            ("docs", Item::Dir(test_id(5))), ("docs/x", test_file(6)),
        ]);
        let ops = plan(Some(&old), &new).unwrap();
        let order = |forward| positions(&ops, forward).into_iter()
            .map(|idx| ops[idx].path.as_str()).collect::<Vec<_>>();
        assert_eq!(order(false), ["ref.exe", "old"]);
        assert_eq!(order(true), ["docs", "docs/x", "ref.exe"]);
        assert_eq!(plan(None, &new).unwrap().len(), 4);
        assert!(plan(Some(&old), &old).unwrap().is_empty());
        let dir = manifest(&[("old", Item::Dir(test_id(7)))]);
        assert!(plan(Some(&old), &dir).is_err());
        assert!(plan(Some(&dir), &old).is_err());
        assert!(plan(Some(&old), &manifest(&[("OLD", test_file(8))])).is_err());
    }

    #[test]
    fn remove_twice() {
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());
        let parent = required(&local, Mode::Read).unwrap();
        let name = format!("ref-{:032x}", rand::random::<u128>());
        let dir = fs::create(&parent, &name, true).unwrap();
        let expected_dir = Item::Dir(dir.id());
        drop(dir);
        let directory = required(&local.join(&name), Mode::Read).unwrap();
        let file = fs::create(&directory, "test", false).unwrap();
        file.file().write_all(b"same").unwrap();
        let original = Item::File(FileRec::from_node(&file).unwrap());
        drop(file);
        assert!(reclaim(&directory, "test", &original).unwrap());
        assert!(reclaim(&directory, "test", &original).unwrap());
        let replacement = fs::create(&directory, "test", false).unwrap();
        replacement.file().write_all(b"same").unwrap();
        let other = Item::File(FileRec::from_node(&replacement).unwrap());
        drop(replacement);
        assert!(!reclaim(&directory, "test", &original).unwrap());
        assert!(reclaim(&directory, "test", &other).unwrap());
        drop(directory);
        assert!(reclaim(&parent, &name, &expected_dir).unwrap());
        assert!(reclaim(&parent, &name, &expected_dir).unwrap());
    }

    #[test]
    fn reserve_before_staging() {
        let old = manifest(&[("ref-server.exe", test_file(7))]);
        assert_eq!(stage_bytes(10, None).unwrap(), 10);
        assert_eq!(stage_bytes(10, Some(&old)).unwrap(), 11);
        assert!(stage_bytes(u64::MAX, Some(&old)).is_err());
        let prefix = format!("{}/", "文".repeat(240)).repeat(4);
        let dirs = (0..4000).map(|n| fs::parse_rel(&format!("{prefix}{n}")).unwrap()).collect();
        let pkg = Package { spec: old.spec.clone(), dirs, files: vec![] };
        assert_eq!(budget(&pkg, None).unwrap_err().kind, ErrorKind::Capacity);
    }

    #[test]
    fn stamp_vector() {
        let stamp = build_stamp("0.0.1", TARGET);
        assert_eq!(&stamp[..8], b"REFVER01");
        assert_eq!(stamp[8..16], [1, 0, 1, 0, 1, 0, 1, 0]);
        assert_eq!(&stamp[16..22], b"0.0.1\0");
        assert_eq!(&stamp[144..144 + TARGET.len()], TARGET.as_bytes());
        assert_eq!(stamp.len(), 176);
    }
}
