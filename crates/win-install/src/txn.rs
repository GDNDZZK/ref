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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
pub(crate) struct FileRec {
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
        Ok(!node.is_dir()
            && node.id() == self.id
            && node.file().metadata()?.len() == self.bytes
            && digest(node.file())? == self.sha256)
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Manifest {
    generation: u64,
    spec: PackageSpec,
    items: BTreeMap<Rel, Item>,
}

impl Manifest {
    pub(crate) fn version(&self) -> &str {
        &self.spec.display_version
    }

    fn validate(&self) -> R<()> {
        self.spec.validate()?;
        let mut ids = HashSet::new();
        fs::validate_tree(
            self.items
                .iter()
                .filter_map(|(p, i)| matches!(i, Item::File(_)).then_some(p)),
            self.items
                .iter()
                .filter_map(|(p, i)| matches!(i, Item::Dir(_)).then_some(p)),
        )?;
        ensure(
            self.spec.target == TARGET
                && self.generation > 0
                && self.items.len() <= package::MAX_ENTRIES,
        )?;
        for (path, item) in &self.items {
            ensure(ids.insert(item.id()))?;
            for ancestor in parents(path) {
                ensure(matches!(
                    self.items.get(&fs::parse_rel(ancestor)?),
                    Some(Item::Dir(_))
                ))?;
            }
        }
        for exe in ENTRIES {
            ensure(matches!(
                self.items.get(&fs::parse_rel(exe)?),
                Some(Item::File(_))
            ))?;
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
        root.owner
            .check(&node, self.directory.ok_or_else(recovery)?, true)?;
        Ok(node)
    }

    fn area(&self, root: &Locked, new: bool) -> R<Node> {
        let dir = self.directory(root)?;
        let (name, id) = if new {
            ("new", self.new)
        } else {
            ("old", self.old)
        };
        let area = required(&dir.path().join(name), Mode::Read)?;
        root.owner.check(&area, id.ok_or_else(recovery)?, true)?;
        Ok(area)
    }

    fn outcome(&self, decision: Decision, failure: Option<String>) -> Outcome {
        Outcome {
            tx_id: self.tx_id,
            decision,
            from_version: self.old_display.clone(),
            to_version: self.spec.display_version.clone(),
            failure,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Garbage {
    Switch(Txn),
    Stage(Txn),
    Helper {
        tx_id: Id,
        directory: FileId,
        updater: FileRec,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Removal {
    confirmed: entries::EntryFlags,
    digest: Digest,
}

fn prove(ok: bool) -> R<()> {
    if ok { Ok(()) } else { Err(recovery()) }
}

impl Txn {
    fn helper(&self) -> Option<Garbage> {
        Some(Garbage::Helper {
            tx_id: self.tx_id,
            directory: self.directory?,
            updater: self.updater.clone()?,
        })
    }

    fn cached(&self) -> bool {
        self.archive
            .as_ref()
            .is_some_and(|f| f.sha256 == self.spec.archive_sha256)
            && self.new.is_none()
            && self.candidate.is_none()
    }

    fn validate(&self, current: Option<&Manifest>, committed: bool) -> R<()> {
        self.spec.validate()?;
        prove(
            self.tx_id.0 != [0; 16]
                && self.spec.target == TARGET
                && self.generation < u64::MAX
                && self.new.is_some() == self.old.is_some()
                && (self.new.is_none() || self.archive.is_some())
                && (self.archive.is_none() || self.directory.is_some()),
        )?;
        let mut prior;
        let (old, candidate) = if committed {
            // The commit consumed candidate. Reconstruct O's items only for checking plan(O,N).
            let new = current.ok_or_else(recovery)?;
            prove(self.candidate.is_none())?;
            prior = new.clone();
            prior.generation = self.generation;
            for op in &self.ops {
                if let Some(item) = &op.before {
                    prior.items.insert(op.path.clone(), item.clone());
                } else {
                    prior.items.remove(&op.path);
                }
            }
            if self.generation == 0 {
                prove(prior.items.is_empty())?
            } else {
                prior.validate()?
            }
            ((self.generation > 0).then_some(&prior), Some(new))
        } else {
            prove(
                current.map_or(0, |m| m.generation) == self.generation
                    && current.is_none_or(|m| self.old_display == m.version()),
            )?;
            (current, self.candidate.as_ref())
        };
        prove((self.generation == 0) == (self.old_display == self.spec.display_version))?;
        let mut ids = HashSet::new();
        if let Some(m) = old {
            ids.extend(m.items.values().map(Item::id))
        }
        for id in [
            self.directory,
            self.new,
            self.old,
            self.archive.as_ref().map(|a| a.id),
            self.updater.as_ref().map(|u| u.id),
        ]
        .into_iter()
        .flatten()
        {
            prove(ids.insert(id))?;
        }
        prove(
            self.ops.len() <= 2 * package::MAX_ENTRIES
                && self.ops.windows(2).all(|p| p[0].path < p[1].path),
        )?;
        for op in &self.ops {
            let before = old.and_then(|m| m.items.get(&op.path));
            prove(
                self.new.is_some()
                    && before == op.before.as_ref()
                    && op.before != op.after
                    && (!op.absent || (op.after.is_none() && candidate.is_some())),
            )?;
            if let Some(item) = &op.after {
                prove(ids.insert(item.id()))?
            }
        }
        let Some(new) = candidate else {
            return prove(self.updater.is_none());
        };
        new.validate()?;
        prove(
            new.generation == self.generation + 1
                && new.spec == self.spec
                && self.new.is_some()
                && self
                    .archive
                    .as_ref()
                    .is_some_and(|a| a.sha256 == self.spec.archive_sha256),
        )?;
        if let Some(old) = old {
            let updater = self.updater.as_ref().ok_or_else(recovery)?;
            let Some(Item::File(server)) = old.items.get(&fs::parse_rel("ref-server.exe")?) else {
                return Err(recovery());
            };
            prove(server.sha256 == updater.sha256 && server.bytes == updater.bytes)?;
        } else {
            prove(self.updater.is_none())?;
        }
        let expected = plan(old, new)?;
        prove(
            expected.len() == self.ops.len()
                && expected
                    .iter()
                    .zip(&self.ops)
                    .all(|(a, b)| a.path == b.path && a.before == b.before && a.after == b.after),
        )
    }

    fn extends(&self, prev: &Txn) -> bool {
        if prev.candidate.is_some() {
            return false;
        }
        let archive_matches = match (&prev.archive, &self.archive) {
            (None, _) => true,
            (Some(old), Some(new)) => {
                old == new || (old.bytes == 0 && old.id == new.id && prev.new.is_none())
            }
            _ => false,
        };
        self.tx_id == prev.tx_id
            && self.spec == prev.spec
            && self.generation == prev.generation
            && self.old_display == prev.old_display
            && archive_matches
            && prev.directory.is_none_or(|id| self.directory == Some(id))
            && prev.old.is_none_or(|id| self.old == Some(id))
            && prev.new.is_none_or(|id| self.new == Some(id))
            && self.ops.len() >= prev.ops.len()
            && prev
                .ops
                .iter()
                .zip(&self.ops)
                .all(|(a, b)| a.path == b.path && a.before == b.before && a.after == b.after)
    }
}

impl State {
    pub(crate) fn ready(&self) -> bool {
        self.phase == Phase::Ready && !matches!(self.garbage, Some(Garbage::Switch(_)))
    }

    pub(crate) fn runnable(&self) -> bool {
        self.ready() || (self.phase == Phase::Preparing && self.current.is_some())
    }
    pub(crate) fn validate(&self) -> R<()> {
        use Phase::*;
        prove(self.install_id.0 != [0; 16] && self.seq != 0)?;
        if self.seq <= 2 {
            let mut initial = State::initial(self.install_id);
            initial.seq = self.seq;
            return prove(*self == initial);
        }
        let removing = matches!(self.phase, Removing | RemovedPayload);
        let decided = matches!(self.phase, Committed | RolledBack);
        let preparing = matches!(self.phase, Installing | Preparing);
        let active = self.pending.is_some() as u8
            + self.cache.is_some() as u8
            + self.garbage.is_some() as u8;
        prove(active <= 1 && self.removal.is_some() == removing && (!removing || active == 0))?;
        if let Some(r) = self.removal {
            prove(r.confirmed.added || r.confirmed == entries::EntryFlags::default())?;
        }
        if let Some(m) = &self.current {
            m.validate()?;
            let last = self.last.as_ref().ok_or_else(recovery)?;
            let version = if last.decision == Decision::Committed {
                &last.to_version
            } else {
                &last.from_version
            };
            prove(self.phase != Installing && version == m.version())?;
        } else {
            prove(!self.entry_open && !matches!(self.phase, Ready | Preparing | Committed))?;
        }
        if let Some(last) = &self.last {
            prove(
                last.tx_id.0 != [0; 16]
                    && last.failure.is_none() == (last.decision == Decision::Committed)
                    && !last.from_version.is_empty()
                    && !last.to_version.is_empty()
                    && last.from_version.len() < 128
                    && last.to_version.len() < 128,
            )?;
        }
        prove(!matches!(self.phase, Preparing | Prepared) || self.pending.is_some())?;
        if let Some(tx) = &self.pending {
            prove(
                (preparing || (self.phase == Prepared && tx.candidate.is_some()))
                    && self.last.as_ref().is_none_or(|o| o.tx_id != tx.tx_id),
            )?;
            tx.validate(self.current.as_ref(), false)?;
        }
        if let Some(tx) = &self.cache {
            prove(
                self.phase == Ready
                    && tx.cached()
                    && self.last.as_ref().is_none_or(|o| o.tx_id != tx.tx_id),
            )?;
            tx.validate(self.current.as_ref(), false)?;
        }
        if decided {
            prove(matches!(self.garbage, Some(Garbage::Switch(_))))?
        }
        let Some(debt) = &self.garbage else {
            return Ok(());
        };
        prove(decided || matches!(self.phase, Ready | Installing))?;
        match debt {
            Garbage::Switch(tx) => {
                let last = self.last.as_ref().ok_or_else(recovery)?;
                let committed = last.decision == Decision::Committed;
                prove(
                    last.decision != Decision::Cancelled
                        && (committed || tx.candidate.is_some())
                        && *last == tx.outcome(last.decision, last.failure.clone())
                        && (!decided || (self.phase == Committed) == committed),
                )?;
                tx.validate(self.current.as_ref(), committed)
            }
            Garbage::Stage(tx) => {
                if let Some(last) = &self.last {
                    prove(if last.tx_id == tx.tx_id {
                        *last == tx.outcome(Decision::Cancelled, last.failure.clone())
                    } else {
                        tx.cached()
                    })?;
                }
                tx.validate(self.current.as_ref(), false)
            }
            Garbage::Helper { tx_id, .. } => {
                prove(self.phase == Ready && self.last.as_ref().is_some_and(|o| o.tx_id == *tx_id))
            }
        }
    }

    // Start from the whole prior frame. Only fields named by this edge may change.
    pub(crate) fn follows(&self, prev: &State) -> R<()> {
        use Phase::*;
        prove(prev.seq.checked_add(1) == Some(self.seq))?;
        let mut next = prev.clone();
        next.seq = self.seq;
        next.phase = self.phase;
        match (prev.phase, self.phase) {
            (Installing, Installing) if prev.seq == 1 => {}
            (Installing | Preparing, Prepared) => prove(prev.pending.is_some())?,
            (Prepared, Committed | RolledBack) => {
                let mut tx = next.pending.take().ok_or_else(recovery)?;
                if self.phase == Committed {
                    next.current = tx.candidate.take();
                    next.entry_open = tx.generation == 0;
                }
                next.garbage = Some(Garbage::Switch(tx));
                next.last.clone_from(&self.last);
            }
            (Committed | RolledBack, Ready | Installing) => {}
            (Preparing, Ready) | (Installing, Installing)
                if prev.pending.is_some() && self.pending.is_none() =>
            {
                let tx = next.pending.take().ok_or_else(recovery)?;
                if self.cache.is_some() {
                    next.cache = Some(tx);
                } else {
                    if prev.phase == Preparing {
                        next.last = Some(
                            tx.outcome(Decision::Cancelled, Some("preparation interrupted".into())),
                        );
                    }
                    next.garbage = Some(Garbage::Stage(tx));
                }
            }
            (Preparing, Preparing) | (Installing, Installing) | (Ready, Preparing)
                if self.pending.is_some() =>
            {
                let tx = self.pending.as_ref().ok_or_else(recovery)?;
                if let Some(prior) = &prev.pending {
                    prove(tx.extends(prior))?;
                } else if let Some(cache) = next.cache.take() {
                    prove(cache == *tx || tx.extends(&cache))?;
                } else {
                    prove(prev.phase == Ready || prev.seq == 2)?;
                }
                next.pending = Some(tx.clone());
                if prev.phase == Ready {
                    next.entry_open = false;
                }
            }
            (Ready, Ready) | (Installing, Installing) => {
                if prev.cache.is_none()
                    && self.cache.is_some()
                    && prev.pending.is_none()
                    && prev.garbage.is_none()
                {
                    next.cache.clone_from(&self.cache);
                    next.entry_open = false;
                } else if let Some(cache) = next.cache.take() {
                    next.garbage = Some(Garbage::Stage(cache));
                } else if let Some(debt) = next.garbage.take() {
                    if self.garbage.is_some() {
                        let (Garbage::Switch(tx) | Garbage::Stage(tx)) = debt else {
                            return Err(recovery());
                        };
                        next.garbage = tx.helper();
                    }
                } else {
                    prove(next.entry_open)?;
                    next.entry_open = false;
                }
            }
            (Ready | Installing, Removing) => next.removal = self.removal,
            (Removing, RemovedPayload) => {}
            _ => return Err(recovery()),
        }
        prove(*self == next)
    }
}

fn parents(path: &Rel) -> impl Iterator<Item = &str> {
    path.as_str()
        .match_indices('/')
        .map(move |(i, _)| &path.as_str()[..i])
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
        let Some(Item::Dir(id)) = m.items.get(&rel) else {
            return Err(conflict(&rel));
        };
        let leaf = prefix.rsplit('/').next().unwrap();
        let Some(next) = fs::open(&parent.path().join(leaf), Mode::Read).map_err(|e| e.at(&rel))?
        else {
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
    let Some(parent) = parent(root, m, path)? else {
        return Ok(None);
    };
    fs::open(&parent.path().join(name(path)), mode).map_err(|e| e.at(path))
}

fn verified(node: Option<Node>, item: &Item, path: &Rel) -> R<Node> {
    if let Some(n) = node
        && item.matches(&n)?
    {
        return Ok(n);
    }
    Err(conflict(path))
}

fn verify_tree(root: &Locked, m: &Manifest, ops: &[Op], forward: bool) -> R<Vec<Node>> {
    let mut pinned = Vec::with_capacity(m.items.len());
    for (path, item) in &m.items {
        let actual = product(root, m, path, Mode::Read)?;
        if !forward && ops.iter().any(|op| op.path == *path && op.absent) {
            if actual.is_some() {
                return Err(conflict(path));
            }
        } else {
            pinned.push(verified(actual, item, path)?);
        }
    }
    for op in ops {
        let expected = if forward { &op.after } else { &op.before };
        if expected.is_none()
            && (matches!(op.before, Some(Item::File(_))) || !forward)
            && fs::open(&root.app.path().join(op.path.as_str()), Mode::Read)?.is_some()
        {
            return Err(conflict(&op.path));
        }
    }
    Ok(pinned)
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
        if prior.is_some()
            && next.is_some()
            && !matches!((prior, next), (Some(Item::File(_)), Some(Item::File(_))))
        {
            return Err(conflict(path));
        }
        result.push(Op {
            path: path.clone(),
            before: prior.cloned(),
            after: next.cloned(),
            absent: false,
        });
    }
    Ok(result)
}

fn diff(root: &Locked, old: Option<&Manifest>, new: &Manifest) -> R<Vec<Op>> {
    let mut ops = plan(old, new)?;
    if let Some(m) = old {
        for (path, item) in &m.items {
            let node = product(root, m, path, Mode::Read)?;
            if node.is_none() && !new.items.contains_key(path) {
                let op = ops
                    .iter_mut()
                    .find(|op| op.path == *path)
                    .ok_or_else(recovery)?;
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
    Ok(store::runnable(owner)?.current()?.version().into())
}

pub fn last(owner: &Identity) -> R<Option<Outcome>> {
    ensure(read_launch_identity(&owner.app)? == *owner)?;
    Ok(store::runnable(owner)?.last)
}

pub struct Workspace {
    pub tx_id: Id,
    pub generation: u64,
    pub archive: File,
    pub cached: bool,
    node: Node,
    tx: Txn,
}

fn next_workspace(root: &Locked, state: &State, spec: &PackageSpec) -> R<Workspace> {
    spec.validate()?;
    ensure(spec.target == root.owner.target)?;
    let generation = state.current.as_ref().map_or(0, |m| m.generation);
    let old_display = state
        .current
        .as_ref()
        .map_or_else(|| spec.display_version.clone(), |m| m.version().into());
    display(root, &old_display, None, true)?;
    ensure(generation == 0 || spec.display_version != old_display)?;
    if let Some(cached_tx) = &state.cache {
        ensure(cached_tx.spec == *spec && cached_tx.generation == generation)?;
        verify_work(root, cached_tx, Layout::Before)?;
        let dir = cached_tx.directory(root)?;
        let zip = required(&dir.path().join("package.zip"), Mode::Read)?;
        work_proof(
            cached_tx
                .archive
                .as_ref()
                .ok_or_else(recovery)?
                .matches(&zip)?,
        )?;
        let mut archive = zip.file().try_clone()?;
        archive.rewind()?;
        let mut tx_id = Id(rand::random());
        while tx_id == cached_tx.tx_id {
            tx_id = Id(rand::random());
        }
        let tx = Txn {
            tx_id,
            generation,
            spec: spec.clone(),
            old_display,
            directory: None,
            archive: cached_tx.archive.clone(),
            updater: None,
            new: None,
            old: None,
            candidate: None,
            ops: Vec::new(),
        };
        return Ok(Workspace {
            tx_id,
            generation,
            archive,
            cached: true,
            node: zip,
            tx,
        });
    }
    let tx_id = Id(rand::random());
    let mut tx = Txn {
        tx_id,
        generation,
        spec: spec.clone(),
        old_display,
        directory: None,
        archive: None,
        updater: None,
        new: None,
        old: None,
        candidate: None,
        ops: Vec::new(),
    };
    let dir = fs::create(&root.work, &tx_id.to_string(), true)?;
    let dir_id = dir.id();
    tx.directory = Some(dir_id);
    drop(dir);
    let zip = match (|| -> R<Node> {
        let dir = tx.directory(root)?;
        fs::create(&dir, "package.zip", false)
    })() {
        Ok(zip) => zip,
        Err(err) => {
            let _ = reclaim(&root.work, &tx_id.to_string(), &Item::Dir(dir_id));
            return Err(err);
        }
    };
    tx.archive = Some(FileRec::from_node(&zip)?);
    let mut archive = zip.file().try_clone()?;
    archive.rewind()?;
    Ok(Workspace {
        tx_id,
        generation,
        archive,
        cached: false,
        node: zip,
        tx,
    })
}

fn check_update(state: &State) -> R<()> {
    prove(state.runnable())
}

pub fn update_allowed(owner: &Identity) -> R<()> {
    ensure(read_launch_identity(&owner.app)? == *owner)?;
    check_update(&store::runnable(owner)?)
}

pub fn begin(root: &Locked, spec: &PackageSpec) -> R<Workspace> {
    let mut state = store::resync(root)?;
    if state.phase == Phase::Preparing && state.current.is_some() {
        let id = state.pending.as_ref().ok_or_else(recovery)?.tx_id;
        abort(root, id)?;
        state = store::resync(root)?;
    }
    check_update(&state)?;
    if state.entry_open {
        state.entry_open = false;
        persist(root, &mut state)?;
    }
    if !collect_inner(root, &mut state)?.is_empty() {
        return Err(helper_busy());
    }
    if state.cache.as_ref().is_some_and(|tx| tx.spec != *spec) {
        evict_cache(root, &mut state)?;
    }
    next_workspace(root, &state, spec)
}

fn inspect_work(work: &mut Workspace) -> R<Package> {
    ensure(
        work.tx.archive.as_ref().ok_or_else(recovery)?.id == work.node.id()
            && work.generation == work.tx.generation
            && work.tx.candidate.is_none(),
    )?;
    let file = work.node.file();
    if !work.cached {
        file.sync_all()?;
        work.tx.archive = Some(FileRec::from_node(&work.node)?);
    }
    if file.metadata()?.len() > package::MAX_ARCHIVE_BYTES {
        return Err(MaintenanceError::new(ErrorKind::InvalidPackage, "archive"));
    }
    package::inspect(file, &work.tx.spec)
}

fn cleanup_workspace(root: &Locked, work: Workspace) -> R<()> {
    let Workspace {
        tx_id,
        archive,
        node,
        tx,
        ..
    } = work;
    drop(archive);
    drop(node);
    let Some(dir) = fs::open(&tx.path(root), Mode::Read)? else {
        return Ok(());
    };
    let Some(dir_id) = tx.directory else {
        return Ok(());
    };
    if !dir.is_dir() || dir.id() != dir_id {
        return Ok(());
    }
    if tx.new.is_some() {
        let _ = clean_area(&dir, &tx, true);
    }
    if let Some(old_id) = tx.old {
        let _ = reclaim(&dir, "old", &Item::Dir(old_id));
    }
    if let Some(updater) = &tx.updater {
        let _ = reclaim(&dir, "updater.exe", &Item::File(updater.clone()));
    }
    if let Some(arch) = &tx.archive
        && let Some(file) = fs::open(&dir.path().join("package.zip"), Mode::Modify)?
        && !file.is_dir()
        && file.id() == arch.id
    {
        fs::remove(file)?;
    }
    drop(dir);
    let _ = reclaim(&root.work, &tx_id.to_string(), &Item::Dir(dir_id));
    Ok(())
}

pub fn cache(root: &Locked, mut work: Workspace) -> R<()> {
    let mut state = load(root)?;
    ensure(state.phase == Phase::Ready)?;
    if work.cached {
        ensure(state.cache.as_ref().is_some_and(|tx| {
            tx.spec == work.tx.spec
                && tx.generation == work.generation
                && tx.archive.as_ref().map(|a| a.id) == Some(work.node.id())
        }))?;
        inspect_work(&mut work)?;
        return Ok(());
    }
    if let Err(err) = inspect_work(&mut work) {
        let _ = cleanup_workspace(root, work);
        return Err(err);
    }
    ensure(state.cache.is_none() && state.pending.is_none() && state.garbage.is_none())?;
    state.cache = Some(work.tx.clone());
    state.entry_open = false;
    if let Err(err) = persist(root, &mut state) {
        let _ = cleanup_workspace(root, work);
        return Err(err);
    }
    Ok(())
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
    let wide = FileId {
        volume: u64::MAX,
        id: [u8::MAX; 16],
    };
    let placeholder = FileRec {
        id: wide,
        bytes: u64::MAX,
        sha256: Digest([0; 32]),
    };
    let mut items = BTreeMap::new();
    for dir in &pkg.dirs {
        items.insert(dir.clone(), Item::Dir(wide));
    }
    for f in &pkg.files {
        items.insert(f.path.clone(), Item::File(placeholder.clone()));
    }
    let candidate = Manifest {
        generation: u64::MAX,
        spec: pkg.spec.clone(),
        items,
    };
    let mut paths: BTreeSet<_> = candidate.items.keys().collect();
    if let Some(old) = prior {
        paths.extend(old.items.keys());
    }
    let ops = paths
        .into_iter()
        .map(|path| Op {
            path: path.clone(),
            before: prior.and_then(|m| m.items.get(path)).cloned(),
            after: candidate.items.get(path).cloned(),
            absent: false,
        })
        .collect();
    let mut upper = State::initial(Id([0; 16]));
    upper.seq = u64::MAX;
    upper.current = prior.cloned();
    let tx = Txn {
        tx_id: Id([0; 16]),
        generation: u64::MAX,
        spec: pkg.spec.clone(),
        old_display: prior
            .map_or(pkg.spec.display_version.as_str(), Manifest::version)
            .into(),
        directory: Some(wide),
        new: Some(wide),
        old: Some(wide),
        archive: Some(placeholder.clone()),
        updater: Some(placeholder),
        candidate: Some(candidate),
        ops,
    };
    upper.last = Some(tx.outcome(Decision::RolledBack, Some(String::new())));
    upper.garbage = Some(Garbage::Switch(tx));
    upper.removal = Some(Removal {
        confirmed: entries::EntryFlags::default(),
        digest: Digest([0; 32]),
    });
    store::check_budget(&upper)?;
    stage_bytes(pkg.files.iter().map(|f| f.bytes).sum(), prior)
}

fn stage(root: &Locked, current: Option<&Manifest>, work: &mut Workspace, pkg: &Package) -> R<()> {
    let dir = work.tx.directory(root)?;
    let required_bytes = budget(pkg, current)?;
    if fs::free_space(&dir)? < required_bytes {
        return Err(MaintenanceError::new(ErrorKind::Capacity, "work"));
    }
    work.tx.new = Some(fs::create(&dir, "new", true)?.id());
    work.tx.old = Some(fs::create(&dir, "old", true)?.id());
    let area = work.tx.area(root, true)?;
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
    if let Some(old) = current {
        paths.extend(old.items.keys().cloned());
    }
    for path in paths {
        let prior = current.and_then(|m| m.items.get(&path));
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
        let index = work.tx.ops.len();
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
        work.tx.ops.push(Op {
            path,
            before: prior.cloned(),
            after,
            absent: false,
        });
        #[cfg(ref_setup_fixture)]
        fixture_boundary("stage", index);
    }
    let new = Manifest {
        generation: work.tx.generation.checked_add(1).ok_or_else(recovery)?,
        spec: work.tx.spec.clone(),
        items,
    };
    new.validate()?;
    let ops = diff(root, current, &new)?;
    ensure(
        ops.iter()
            .zip(&work.tx.ops)
            .all(|(a, b)| a.path == b.path && a.after == b.after)
            && ops.len() == work.tx.ops.len(),
    )?;
    work.tx.ops = ops;
    work.tx.candidate = Some(new);
    display(root, &work.tx.old_display, None, true)?;
    Ok(())
}

pub fn prepare(root: &Locked, mut work: Workspace) -> R<PathBuf> {
    let mut state = load(root)?;
    ensure(state.phase == Phase::Ready)?;
    let prepared = (|| -> R<PathBuf> {
        let pkg = inspect_work(&mut work)?;
        if work.cached {
            ensure(state.cache.as_ref().is_some_and(|tx| {
                tx.spec == work.tx.spec
                    && tx.generation == work.generation
                    && tx.archive.as_ref().map(|a| a.id) == Some(work.node.id())
            }))?;
            let archive_bytes = work.node.file().metadata()?.len();
            let required_bytes = budget(&pkg, state.current.as_ref())?
                .checked_add(archive_bytes)
                .ok_or_else(recovery)?;
            if fs::free_space(&root.work)? < required_bytes {
                return Err(MaintenanceError::new(ErrorKind::Capacity, "work"));
            }
            let dir = fs::create(&root.work, &work.tx_id.to_string(), true)?;
            work.tx.directory = Some(dir.id());
            let zip = fs::create(&dir, "package.zip", false)?;
            work.tx.archive = Some(FileRec::from_node(&zip)?);
            let mut src = work.node.file();
            src.rewind()?;
            io::copy(&mut src, &mut zip.file())?;
            zip.file().sync_all()?;
            let copy = FileRec::from_node(&zip)?;
            ensure(copy.sha256 == work.tx.spec.archive_sha256 && copy.bytes == archive_bytes)?;
            work.tx.archive = Some(copy);
            let mut cloned = zip.file().try_clone()?;
            cloned.rewind()?;
            work.archive = cloned;
            work.node = zip;
        }
        stage(root, state.current.as_ref(), &mut work, &pkg)?;
        check_moves(root, &state, &work.tx, Mode::Read)?;
        let old = state.current()?;
        let path = fs::parse_rel("ref-server.exe")?;
        let Some(Item::File(expected)) = old.items.get(&path) else {
            return Err(recovery());
        };
        let server = product(root, old, &path, Mode::Read)?.ok_or_else(recovery)?;
        ensure(expected.matches(&server)?)?;
        let dir = work.tx.directory(root)?;
        let updater = fs::create(&dir, "updater.exe", false)?;
        let mut from = server.file();
        from.rewind()?;
        io::copy(&mut from, &mut updater.file())?;
        updater.file().sync_all()?;
        let copy = FileRec::from_node(&updater)?;
        ensure(copy.sha256 == expected.sha256 && copy.bytes == expected.bytes)?;
        work.tx.updater = Some(copy);
        Ok(updater.path().to_path_buf())
    })();
    let updater_path = match prepared {
        Ok(path) => path,
        Err(err) => {
            let _ = cleanup_workspace(root, work);
            return Err(err);
        }
    };
    if work.cached
        && let Err(err) = evict_cache(root, &mut state)
    {
        let _ = cleanup_workspace(root, work);
        return Err(err);
    }
    state.phase = Phase::Preparing;
    state.pending = Some(work.tx);
    state.entry_open = false;
    persist(root, &mut state)?;
    Ok(updater_path)
}

pub(crate) fn verify_helper(root: &Locked, id: Id) -> R<()> {
    let state = load(root)?;
    let tx = state.pending(id)?;
    ensure(
        state.phase == Phase::Preparing
            && tx.generation == state.current()?.generation
            && tx.candidate.is_some(),
    )?;
    let dir = tx.directory(root)?;
    let updater = required(&dir.path().join("updater.exe"), Mode::Read)?;
    let zip = required(&dir.path().join("package.zip"), Mode::Read)?;
    let copy = tx.updater.as_ref().ok_or_else(recovery)?;
    let archive = tx.archive.as_ref().ok_or_else(recovery)?;
    let server = fs::parse_rel("ref-server.exe")?;
    let Some(Item::File(expected)) = state.current()?.items.get(&server) else {
        return Err(recovery());
    };
    ensure(
        copy.sha256 == expected.sha256
            && copy.matches(&updater)?
            && archive.sha256 == tx.spec.archive_sha256
            && archive.matches(&zip)?,
    )
}

pub fn validate(root: &Locked, id: Id, generation: u64, sha: Digest) -> R<()> {
    let state = load(root)?;
    let tx = state.pending(id)?;
    ensure(
        state.phase == Phase::Preparing
            && state.current()?.generation == generation
            && tx.generation == generation
            && tx.spec.archive_sha256 == sha
            && tx.candidate.is_some(),
    )
}

fn positions(ops: &[Op], install: bool) -> Vec<usize> {
    let mut indices: Vec<_> = (0..ops.len())
        .filter(|&i| {
            if install {
                ops[i].after.is_some()
            } else {
                !ops[i].absent && matches!(ops[i].before, Some(Item::File(_)))
            }
        })
        .collect();
    indices.sort_by_key(|&i| {
        let op = &ops[i];
        let entry = ENTRIES.contains(&op.path.as_str());
        if !install {
            return u8::from(!entry);
        }
        if matches!(op.after, Some(Item::Dir(_))) {
            0
        } else if entry {
            2
        } else {
            1
        }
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

fn check_moves(root: &Locked, state: &State, tx: &Txn, mode: Mode) -> R<()> {
    let new = tx.candidate.as_ref().ok_or_else(recovery)?;
    let new_area = tx.area(root, true)?;
    let _old_area = tx.area(root, false)?;
    // Retired directories stay in A until cleanup. Test delete access before
    // committing to a generation whose cleanup might otherwise be impossible.
    for op in &tx.ops {
        if op.absent || !matches!(op.before, Some(Item::Dir(_))) {
            continue;
        }
        let item = op.before.as_ref().ok_or_else(recovery)?;
        let node = verified(
            product(root, state.current()?, &op.path, mode)?,
            item,
            &op.path,
        )?;
        fs::check_movable(&node)?;
    }
    for i in positions(&tx.ops, false) {
        let op = &tx.ops[i];
        let old = state.current()?;
        let item = op.before.as_ref().ok_or_else(recovery)?;
        let source = verified(product(root, old, &op.path, mode)?, item, &op.path)?;
        fs::check_movable(&source)?;
        parent(root, old, &op.path)?.ok_or_else(recovery)?;
    }
    for i in positions(&tx.ops, true) {
        let op = &tx.ops[i];
        let item = op.after.as_ref().ok_or_else(recovery)?;
        let source = verified(slot(&new_area, i, mode)?, item, &op.path)?;
        fs::check_movable(&source)?;
        if parent(root, new, &op.path)?.is_none() {
            let path = fs::parse_rel(parents(&op.path).last().ok_or_else(recovery)?)?;
            let j = tx
                .ops
                .binary_search_by(|op| op.path.cmp(&path))
                .map_err(|_| recovery())?;
            let expected = new.items.get(&path).ok_or_else(recovery)?;
            verified(slot(&new_area, j, Mode::Read)?, expected, &path)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Prepared,
    Before,
    After,
    ClearNew,
    ClearOld,
}

impl Layout {
    fn cleaning(self) -> bool {
        matches!(self, Self::ClearOld | Self::ClearNew)
    }

    fn permits(self, new: bool) -> bool {
        match self {
            Self::Prepared => true,
            Self::Before | Self::ClearNew => new,
            Self::After | Self::ClearOld => !new,
        }
    }
}

fn work_proof(ok: bool) -> R<()> {
    prove(ok).map_err(field("work"))
}

fn verify_area(dir: &Node, tx: &Txn, layout: Layout, new: bool) -> R<()> {
    let (name, id) = if new {
        ("new", tx.new)
    } else {
        ("old", tx.old)
    };
    let Some(area) = fs::open(&dir.path().join(name), Mode::Read)? else {
        return work_proof(id.is_none() || layout.cleaning());
    };
    work_proof(area.is_dir() && Some(area.id()) == id)?;
    if !layout.permits(new) {
        return work_proof(area.empty()?);
    }
    let mut allowed = Vec::new();
    for i in positions(&tx.ops, new) {
        let op = &tx.ops[i];
        let item = if new { &op.after } else { &op.before };
        allowed.push(i.to_string());
        let Some(node) = slot(&area, i, Mode::Read)? else {
            work_proof(layout.cleaning() || layout == Layout::Prepared)?;
            continue;
        };
        work_proof(
            item.as_ref().ok_or_else(recovery)?.matches(&node)?
                && (!node.is_dir() || node.empty()?),
        )?;
    }
    let allowed: Vec<_> = allowed.iter().map(String::as_str).collect();
    work_proof(fs::only_children(&area, &allowed)?)
}

fn verify_work(root: &Locked, tx: &Txn, layout: Layout) -> R<()> {
    let Some(dir) = fs::open(&tx.path(root), Mode::Read)? else {
        return work_proof(tx.directory.is_none() || layout.cleaning());
    };
    work_proof(dir.is_dir() && Some(dir.id()) == tx.directory)?;
    work_proof(fs::only_children(
        &dir,
        &["old", "new", "package.zip", "updater.exe"],
    )?)?;
    for (name, expected) in [("package.zip", &tx.archive), ("updater.exe", &tx.updater)] {
        match fs::open(&dir.path().join(name), Mode::Read)? {
            Some(node) => work_proof(match expected {
                Some(f) => f.matches(&node)?,
                None => false,
            })?,
            None => work_proof(expected.is_none() || layout.cleaning())?,
        }
    }
    verify_area(&dir, tx, layout, false)?;
    verify_area(&dir, tx, layout, true)
}

fn check_positions(root: &Locked, state: &State, tx: &Txn) -> R<()> {
    verify_work(root, tx, Layout::Prepared)?;
    let old_area = tx.area(root, false)?;
    let new_area = tx.area(root, true)?;
    let new = tx.candidate.as_ref().ok_or_else(recovery)?;
    if let Some(m) = &state.current {
        for (path, item) in &m.items {
            if tx.ops.binary_search_by(|op| op.path.cmp(path)).is_err() {
                verified(product(root, m, path, Mode::Read)?, item, path)?;
            }
        }
    }
    for (i, op) in tx.ops.iter().enumerate() {
        let m = if op.before.is_some() {
            state.current()?
        } else {
            new
        };
        let actual = product(root, m, &op.path, Mode::Read)?;
        let backed = slot(&old_area, i, Mode::Read)?.is_some();
        let staged = slot(&new_area, i, Mode::Read)?.is_some();
        let old_here = !op.absent && op.before.is_some() && !backed;
        let new_here = op.after.is_some() && !staged;
        prove(!(old_here && new_here))?;
        if !old_here && !new_here {
            prove(actual.is_none())?;
            continue;
        }
        let want = if old_here { &op.before } else { &op.after };
        let node = verified(actual, want.as_ref().ok_or_else(recovery)?, &op.path)?;
        if new_here && node.is_dir() {
            let children: Vec<_> = new
                .items
                .keys()
                .filter(|path| parents(path).last() == Some(op.path.as_str()))
                .map(name)
                .collect();
            prove(fs::only_children(&node, &children)?)?;
        }
    }
    root.recheck()?;
    let actual = store::Key::existing(false)?.display()?;
    prove(actual == tx.old_display || actual == new.version())
}

// Only the isolated libtest child participates. No path or success frame is injected.
#[cfg(ref_setup_fixture)]
fn fixture_boundary(event: &str, index: usize) {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new("--exact"))
        || std::env::args_os().nth(2).as_deref() != Some(std::ffi::OsStr::new("interrupt_child"))
    {
        return;
    }
    let mut output = io::stdout().lock();
    writeln!(output, "\nBOUNDARY {event} {index}").unwrap();
    output.flush().unwrap();
    let mut signal = [0];
    io::stdin().read_exact(&mut signal).unwrap();
    assert_eq!(signal, *b"+");
}

fn switch(root: &Locked, state: &State, tx: &Txn) -> R<()> {
    let new = tx.candidate.as_ref().ok_or_else(recovery)?;
    let old_area = tx.area(root, false)?;
    let new_area = tx.area(root, true)?;
    for i in positions(&tx.ops, false) {
        let op = &tx.ops[i];
        let item = op.before.as_ref().ok_or_else(recovery)?;
        let node = verified(
            product(root, state.current()?, &op.path, Mode::Modify)?,
            item,
            &op.path,
        )?;
        move_item(node, &old_area, &i.to_string(), item, &op.path)?;
        #[cfg(ref_setup_fixture)]
        fixture_boundary("backup", i);
    }
    for i in positions(&tx.ops, true) {
        let op = &tx.ops[i];
        let item = op.after.as_ref().ok_or_else(recovery)?;
        let target = parent(root, new, &op.path)?.ok_or_else(recovery)?;
        let node = verified(slot(&new_area, i, Mode::Modify)?, item, &op.path)?;
        move_item(node, &target, name(&op.path), item, &op.path)?;
        #[cfg(ref_setup_fixture)]
        fixture_boundary("publish", i);
    }
    let _pins = verify_tree(root, new, &tx.ops, true)?;
    verify_work(root, tx, Layout::After)?;
    // Recheck O immediately before the one permitted registry transition.
    display(root, &tx.old_display, None, true)?;
    display(root, new.version(), Some(&tx.old_display), true)?;
    #[cfg(ref_setup_fixture)]
    fixture_boundary("display", 0);
    Ok(())
}

/// The last valid snapshot is still Prepared. A present file is never removed to clear
/// a collision: each transfer requires exactly one known source and an absent destination.
fn rollback(root: &Locked, state: &mut State, failure: String) -> R<Outcome> {
    prove(state.phase == Phase::Prepared && root.run.is_some() && store::resync(root)? == *state)?;
    let tx = state.pending.as_ref().ok_or_else(recovery)?;
    check_positions(root, state, tx)?;
    reverse_moves(root, state, tx)?;
    verify_work(root, tx, Layout::Before)?;
    if let Some(m) = &state.current {
        verify_tree(root, m, &tx.ops, false)?;
    } else {
        prove(fs::only_children(&root.app, &[CONTROL])?)?;
    }
    display(root, &tx.old_display, Some(&tx.spec.display_version), true)?;
    let outcome = tx.outcome(Decision::RolledBack, Some(failure));
    decide(root, state, outcome)
}

fn reverse_moves(root: &Locked, state: &State, tx: &Txn) -> R<()> {
    let new = tx.candidate.as_ref().ok_or_else(recovery)?;
    let new_area = tx.area(root, true)?;
    let old_area = tx.area(root, false)?;
    for i in positions(&tx.ops, true).into_iter().rev() {
        let op = &tx.ops[i];
        let item = op.after.as_ref().ok_or_else(recovery)?;
        if let Some(staged) = slot(&new_area, i, Mode::Read)? {
            verified(Some(staged), item, &op.path)?;
        } else {
            let node = verified(product(root, new, &op.path, Mode::Modify)?, item, &op.path)?;
            move_item(node, &new_area, &i.to_string(), item, &op.path)?;
            #[cfg(ref_setup_fixture)]
            fixture_boundary("unpublish", i);
        }
    }
    for i in positions(&tx.ops, false).into_iter().rev() {
        let op = &tx.ops[i];
        let item = op.before.as_ref().ok_or_else(recovery)?;
        if slot(&old_area, i, Mode::Read)?.is_some() {
            let backup = slot(&old_area, i, Mode::Modify)?.ok_or_else(recovery)?;
            let target = parent(root, state.current()?, &op.path)?.ok_or_else(recovery)?;
            let node = verified(Some(backup), item, &op.path)?;
            move_item(node, &target, name(&op.path), item, &op.path)?;
            #[cfg(ref_setup_fixture)]
            fixture_boundary("restore", i);
        } else {
            verified(
                product(root, state.current()?, &op.path, Mode::Read)?,
                item,
                &op.path,
            )?;
        }
    }
    Ok(())
}

fn verify_decision(root: &Locked, state: &State) -> R<Vec<Node>> {
    prove(root.run.is_some() && store::resync(root)? == *state)?;
    check_decision(root, state)
}

fn check_decision(root: &Locked, state: &State) -> R<Vec<Node>> {
    let Some(Garbage::Switch(tx)) = &state.garbage else {
        return Err(recovery());
    };
    let committed = state.last.as_ref().ok_or_else(recovery)?.decision == Decision::Committed;
    let cleaning = matches!(state.phase, Phase::Ready | Phase::Installing);
    let layout = match (committed, cleaning) {
        (true, true) => Layout::ClearOld,
        (true, false) => Layout::After,
        (false, true) => Layout::ClearNew,
        (false, false) => Layout::Before,
    };
    verify_work(root, tx, layout)?;
    if committed {
        retired(root, state.current()?, tx, cleaning, false)?;
    }
    if let Some(m) = &state.current {
        verify_tree(root, m, &tx.ops, committed)
    } else {
        prove(fs::only_children(&root.app, &[CONTROL])?)?;
        Ok(Vec::new())
    }
}

fn decision_display(root: &Locked, state: &State, repair: bool) -> R<()> {
    let last = state.last.as_ref().ok_or_else(recovery)?;
    let (wanted, other) = if last.decision == Decision::Committed {
        (&last.to_version, &last.from_version)
    } else {
        (&last.from_version, &last.to_version)
    };
    display(root, wanted, repair.then_some(other.as_str()), repair)
}

fn complete(root: &Locked, state: &mut State) -> R<()> {
    let pins = verify_decision(root, state)?;
    decision_display(root, state, true)?;
    state.phase = if state.current.is_some() {
        Phase::Ready
    } else {
        Phase::Installing
    };
    persist(root, state)?;
    drop(pins);
    #[cfg(ref_setup_fixture)]
    fixture_boundary("ready", 0);
    // A still-running updater is expected to survive this pass. Its ledger is not discarded.
    collect_inner(root, state)?;
    Ok(())
}

fn decide(root: &Locked, state: &mut State, outcome: Outcome) -> R<Outcome> {
    let mut tx = state.pending.take().ok_or_else(recovery)?;
    if outcome.decision == Decision::Committed {
        state.current = Some(tx.candidate.take().ok_or_else(recovery)?);
        state.phase = Phase::Committed;
        state.entry_open = tx.generation == 0;
    } else {
        state.phase = Phase::RolledBack;
    }
    state.garbage = Some(Garbage::Switch(tx));
    state.last = Some(outcome.clone());
    persist(root, state)?;
    complete(root, state)?;
    Ok(outcome)
}

fn check_intent(root: &Locked, state: &State, id: Id) -> R<()> {
    ensure(root.run.is_some() && matches!(state.phase, Phase::Preparing | Phase::Installing))?;
    let tx = state.pending(id)?;
    let new = tx.candidate.as_ref().ok_or_else(recovery)?;
    ensure(diff(root, state.current.as_ref(), new)? == tx.ops)?;
    verify_work(root, tx, Layout::Before)?;
    check_moves(root, state, tx, Mode::Modify)?;
    display(root, &tx.old_display, None, true)
}

pub fn apply(root: &Locked, id: Id) -> R<Outcome> {
    let mut state = store::resync(root)?;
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
    #[cfg(ref_setup_fixture)]
    fixture_boundary("prepared", 0);
    if let Err(e) = switch(root, &state, tx) {
        return rollback(root, &mut state, e.to_string());
    }
    let outcome = tx.outcome(Decision::Committed, None);
    // Do not put this write in the catch/rollback region: it may already be durable.
    decide(root, &mut state, outcome)
}

pub fn abort(root: &Locked, id: Id) -> R<Outcome> {
    let mut state = store::resync(root)?;
    prove(state.phase == Phase::Preparing)?;
    let tx = state.pending(id)?;
    check_unpublished(root, &state, tx)?;
    let outcome = tx.outcome(Decision::Cancelled, Some("preparation interrupted".into()));
    state.last = Some(outcome.clone());
    state.garbage = state.pending.take().map(Garbage::Stage);
    state.phase = Phase::Ready;
    persist(root, &mut state)?;
    collect_inner(root, &mut state)?;
    Ok(outcome)
}

fn check_unpublished(root: &Locked, state: &State, tx: &Txn) -> R<()> {
    display(root, &tx.old_display, None, false)?;
    if state.current.is_none() {
        prove(fs::only_children(&root.app, &[CONTROL])?)?
    }
    if let Some(new) = &tx.candidate {
        prove(diff(root, state.current.as_ref(), new)? == tx.ops)?;
    } else if tx.new.is_none() {
        // A partial ZIP moved aside for inspection is no longer a deletion target.
        return verify_work(root, tx, Layout::ClearNew);
    }
    verify_work(root, tx, Layout::Before)
}

#[derive(Clone, Debug)]
pub struct OwnedItem {
    pub tx_id: Id,
    pub name: String,
}

/// Absence is success; friction must not turn into a recursive delete.
fn reclaim(parent: &Node, name: &str, want: &Item) -> R<bool> {
    let path = parent.path().join(name);
    let Some(node) = fs::open(&path, Mode::Modify)? else {
        return Ok(true);
    };
    if !want.matches(&node)? || (node.is_dir() && !node.empty()?) {
        return Ok(false);
    }
    fs::remove(node)?;
    Ok(true)
}

fn clean_area(dir: &Node, tx: &Txn, new: bool) -> R<bool> {
    let (name, id) = if new {
        ("new", tx.new)
    } else {
        ("old", tx.old)
    };
    let Some(id) = id else { return Ok(true) };
    let Some(area) = fs::open(&dir.path().join(name), Mode::Read)? else {
        return Ok(true);
    };
    ensure(area.id() == id && area.is_dir())?;
    for (i, op) in tx.ops.iter().enumerate() {
        let item = if new { &op.after } else { &op.before };
        if let Some(item) = item
            && (new || (!op.absent && matches!(item, Item::File(_))))
        {
            if !reclaim(&area, &i.to_string(), item)? {
                return Ok(false);
            }
        }
    }
    drop(area);
    reclaim(dir, name, &Item::Dir(id))
}

fn retired(root: &Locked, current: &Manifest, tx: &Txn, cleaning: bool, remove: bool) -> R<()> {
    let mut dirs = current.clone();
    for op in &tx.ops {
        if let Some(Item::Dir(id)) = op.before {
            dirs.items.insert(op.path.clone(), Item::Dir(id));
        }
    }
    for op in tx.ops.iter().rev() {
        let Some(Item::Dir(id)) = op.before else {
            continue;
        };
        let Some(node) = product(root, &dirs, &op.path, Mode::Read)? else {
            prove(cleaning || op.absent)?;
            continue;
        };
        prove(!op.absent && node.id() == id && node.is_dir())?;
        // Disown obsolete directories containing personal files.
        if !remove || !node.empty()? {
            continue;
        }
        drop(node);
        let parent = parent(root, &dirs, &op.path)?.ok_or_else(recovery)?;
        prove(reclaim(&parent, name(&op.path), &Item::Dir(id))?)?;
    }
    Ok(())
}

fn helper_busy() -> MaintenanceError {
    MaintenanceError::new(ErrorKind::Busy, "work")
}

fn clean_work(root: &Locked, tx: &Txn, committed: bool) -> R<Option<Garbage>> {
    let Some(dir) = fs::open(&tx.path(root), Mode::Read)? else {
        return Ok(None);
    };
    let id = tx.directory.ok_or_else(recovery)?;
    root.owner.check(&dir, id, true)?;
    let forbidden = if committed {
        ("new", tx.new)
    } else {
        ("old", tx.old)
    };
    if let (name, Some(id)) = forbidden {
        work_proof(reclaim(&dir, name, &Item::Dir(id))?)?;
    }
    work_proof(clean_area(&dir, tx, !committed)?)?;
    if let Some(file) = &tx.archive {
        work_proof(reclaim(&dir, "package.zip", &Item::File(file.clone()))?)?;
    }
    if tx.updater.is_some() {
        work_proof(fs::only_children(&dir, &["updater.exe"])?)?;
        return Ok(tx.helper());
    }
    drop(dir);
    work_proof(reclaim(&root.work, &tx.tx_id.to_string(), &Item::Dir(id))?)?;
    Ok(None)
}

fn clean_helper(
    root: &Locked,
    tx_id: Id,
    directory: FileId,
    updater: &FileRec,
) -> R<Vec<OwnedItem>> {
    let name = tx_id.to_string();
    let Some(dir) = fs::open(&root.work.path().join(&name), Mode::Read)? else {
        return Ok(vec![]);
    };
    work_proof(
        dir.is_dir() && dir.id() == directory && fs::only_children(&dir, &["updater.exe"])?,
    )?;
    if let Some(file) = fs::open(&dir.path().join("updater.exe"), Mode::Read)? {
        work_proof(updater.matches(&file)?)?;
        let exe = std::env::current_exe()?;
        if exe == file.path() && required(&exe, Mode::Read)?.id() == updater.id {
            return Ok(vec![OwnedItem {
                tx_id,
                name: "updater.exe".into(),
            }]);
        }
        drop(file);
        work_proof(reclaim(&dir, "updater.exe", &Item::File(updater.clone()))?)?;
    }
    drop(dir);
    work_proof(reclaim(&root.work, &name, &Item::Dir(directory))?)?;
    Ok(vec![])
}

fn collect_inner(root: &Locked, state: &mut State) -> R<Vec<OwnedItem>> {
    if let Some(m) = &state.current {
        display(root, m.version(), None, false)?;
    }
    if state.garbage.is_none() {
        return Ok(vec![]);
    }
    prove(store::resync(root)? == *state)?;
    let remaining = match &state.garbage {
        Some(Garbage::Switch(tx)) => {
            let _pins = verify_decision(root, state)?;
            decision_display(root, state, false)?;
            let committed =
                state.last.as_ref().ok_or_else(recovery)?.decision == Decision::Committed;
            if committed {
                retired(root, state.current()?, tx, true, true)?;
            }
            clean_work(root, tx, committed)?
        }
        Some(Garbage::Stage(tx)) => {
            verify_work(root, tx, Layout::ClearNew)?;
            display(root, &tx.old_display, None, false)?;
            clean_work(root, tx, false)?
        }
        Some(Garbage::Helper { .. }) => state.garbage.clone(),
        None => return Err(recovery()),
    };
    if remaining != state.garbage {
        state.garbage = remaining;
        persist(root, state)?;
    }
    if let Some(Garbage::Helper {
        tx_id,
        directory,
        updater,
    }) = &state.garbage
    {
        display(root, state.current()?.version(), None, false)?;
        let left = clean_helper(root, *tx_id, *directory, updater)?;
        if !left.is_empty() {
            return Ok(left);
        }
        state.garbage = None;
        persist(root, state)?;
    }
    Ok(vec![])
}

pub fn collect(root: &Locked) -> R<Vec<OwnedItem>> {
    let mut state = load(root)?;
    prove(state.phase == Phase::Ready)?;
    collect_inner(root, &mut state)
}

fn evict_cache(root: &Locked, state: &mut State) -> R<()> {
    if state.cache.is_some() {
        ensure(state.garbage.is_none())?;
        state.garbage = state.cache.take().map(Garbage::Stage);
        persist(root, state)?;
        if !collect_inner(root, state)?.is_empty() {
            return Err(recovery());
        }
    }
    Ok(())
}

pub fn recover(root: &Locked) -> R<Outcome> {
    ensure(root.run.is_some())?;
    let mut state = store::resync(root)?;
    match state.phase {
        Phase::Preparing => {
            abort(root, state.pending.as_ref().ok_or_else(recovery)?.tx_id)?;
        }
        Phase::Prepared => {
            rollback(root, &mut state, "interrupted before commit".into())?;
        }
        Phase::Committed | Phase::RolledBack => complete(root, &mut state)?,
        Phase::Ready | Phase::Installing if matches!(state.garbage, Some(Garbage::Switch(_))) => {
            let pins = verify_decision(root, &state)?;
            decision_display(root, &state, true)?;
            drop(pins);
            collect_inner(root, &mut state)?;
        }
        Phase::Ready => {
            collect_inner(root, &mut state)?;
        }
        Phase::Installing | Phase::Removing | Phase::RemovedPayload => return Err(recovery()),
    }
    let durable = load(root)?;
    if durable.garbage.is_some() {
        return Err(helper_busy());
    }
    durable.last.ok_or_else(recovery)
}

fn remove_product(root: &Locked, m: &Manifest) -> R<u32> {
    let mut kept = 0;
    for (path, item) in m.items.iter().rev() {
        let result = (|| {
            let Some(parent) = parent(root, m, path)? else {
                return Ok(true);
            };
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

fn setup_absent(sid: &str) -> R<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND};
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};

    let name: Vec<_> = format!(r"Global\{APP_ID}.Entries.{sid}")
        .encode_utf16()
        .chain([0])
        .collect();
    // A veto only. Never create or wait on Setup's mutex while holding the writer.
    let handle = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
            return Ok(());
        }
        return Err(error.into());
    }
    if unsafe { CloseHandle(handle) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Err(MaintenanceError::new(
        ErrorKind::Busy,
        "Setup entry registration",
    ))
}

fn check_receipt(state: &State, receipt: &entries::EntryReceipt) -> R<()> {
    if state.current.is_none() {
        prove(receipt.is_initial())
    } else {
        Ok(())
    }
}

fn frozen(state: &State, snapshot: &entries::PinnedReceipt) -> R<Removal> {
    let receipt = &snapshot.receipt;
    check_receipt(state, receipt)?;
    prove(receipt.intent.is_none())?;
    let removal = Removal {
        confirmed: receipt.confirmed,
        digest: snapshot.digest,
    };
    prove(state.removal.is_none_or(|plan| plan == removal))?;
    Ok(removal)
}

fn check_display(root: &Locked, state: &State) -> R<()> {
    display(root, expected_display(&root.owner, state), None, false)
}

fn expected_display<'a>(owner: &'a Identity, state: &'a State) -> &'a str {
    state
        .current
        .as_ref()
        .map_or(owner.initial_version.as_str(), Manifest::version)
}

fn check_removal(root: &Locked, state: &State) -> R<()> {
    if state.phase == Phase::Prepared {
        return check_positions(root, state, state.pending.as_ref().ok_or_else(recovery)?);
    }
    if let Some(Garbage::Switch(tx)) = &state.garbage {
        // Read-only veto: recovery will revalidate and sync before making any change.
        let _pins = check_decision(root, state)?;
        let actual = store::Key::existing(false)?.display()?;
        return prove(actual == tx.old_display || actual == tx.spec.display_version);
    }
    check_display(root, state)
}

fn remove_plan(root: &Locked) -> R<Removal> {
    prove(root.run.is_some())?;
    setup_absent(&root.owner.sid)?;
    let state = store::resync(root)?;
    prove(state.phase != Phase::RemovedPayload)?;
    let initial = frozen(&state, &entries::snapshot(root, Mode::Read)?)?;
    match state.phase {
        Phase::Removing => {
            check_display(root, &state)?;
            return state.removal.ok_or_else(recovery);
        }
        Phase::Installing => prove(fs::only_children(&root.app, &[CONTROL])?)?,
        _ => {
            recover(root)?;
        }
    }
    let mut state = load(root)?;
    if let Some(tx) = &state.pending {
        prove(state.phase == Phase::Installing)?;
        check_unpublished(root, &state, tx)?;
        state.garbage = state.pending.take().map(Garbage::Stage);
        persist(root, &mut state)?;
    }
    if !collect_inner(root, &mut state)?.is_empty() {
        return Err(helper_busy());
    }
    evict_cache(root, &mut state)?;
    check_display(root, &state)?;
    let receipt = entries::snapshot(root, Mode::SlotWrite)?;
    let plan = frozen(&state, &receipt)?;
    prove(initial == plan)?;
    state.removal = Some(plan);
    state.phase = Phase::Removing;
    persist(root, &mut state)?;
    Ok(plan)
}

fn remove_execute(root: Locked) -> R<u32> {
    prove(root.run.is_some())?;
    setup_absent(&root.owner.sid)?;
    let state = store::resync(&root)?;
    prove(state.phase == Phase::Removing)?;
    check_display(&root, &state)?;
    let receipt = entries::snapshot(&root, Mode::Read)?;
    frozen(&state, &receipt)?;
    let mut kept = receipt.remove_links()?;
    if let Some(m) = &state.current {
        kept += remove_product(&root, m)?;
    }
    if !fs::only_children(&root.app, &[CONTROL])? {
        kept += 1
    }
    drop(receipt);
    let tail = reserve_tail(root, &state)?;
    store::persist_removed(&tail.owner, &tail.slots, &state)?;
    Ok(kept + finish_removed(tail)?)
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
    ensure(ENTRIES.contains(&name) && read_launch_identity(&owner.app)? == *owner)?;
    let state = store::runnable(owner)?;
    let path = fs::parse_rel(name)?;
    let item = state.current()?.items.get(&path).ok_or_else(recovery)?;
    let node = required(&owner.app.join(name), Mode::Read)?;
    ensure(item.matches(&node)?)?;
    Ok(node)
}

pub fn discard(root: &Locked, work: Workspace) -> R<()> {
    let _ = load(root)?;
    if work.cached {
        drop(work);
        return Ok(());
    }
    cleanup_workspace(root, work)
}

fn filename(path: &Path) -> R<&str> {
    path.file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(identity_error)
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
    ensure(
        fs::only_children(app, &[CONTROL])?
            && fs::only_children(&bin, &["ref.exe"])?
            && fs::only_children(
                &control,
                &[MAINT, "bin", filename(exe.path())?, filename(dat.path())?],
            )?,
    )?;
    let key = store::Key::existing(true)?;
    key.first(app.path(), uninstall, &spec.display_version)?;
    let install_id = Id(rand::random());
    let record = fs::create(&control, "identity.json", false)?;
    let writer = fs::create(&control, "writer.lock", false)?;
    let run = fs::create(&control, "run.lock", false)?;
    let work = fs::create(&control, "work", true)?;
    let owner = Identity {
        schema: 1,
        install_id,
        app_id: APP_ID.into(),
        sid,
        app: app.path().into(),
        target: spec.target.clone(),
        kind: "all".into(),
        initial_version: spec.display_version.clone(),
        created_app_dir: created,
        directory: app.id(),
        control: control.id(),
        bin: bin.id(),
        identity_file: record.id(),
        slots: [
            store::create_slot(&control, install_id, 0)?,
            store::create_slot(&control, install_id, 1)?,
        ],
        writer: writer.id(),
        run: run.id(),
        work: work.id(),
        entries: entries::initialize(&control, install_id)?,
        uninstaller: uninstall.into(),
        uninstall_id: exe.id(),
        uninstall_data: dat.id(),
        maint_sha256: digest(maint.file())?,
        launcher_sha256: digest(launcher.file())?,
        maintenance_id: maint.id(),
        launcher_id: launcher.id(),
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
    let profile = if cfg!(ref_setup_fixture) {
        "fixture"
    } else {
        "production"
    };
    serde_json::to_vec(&BuildManifest {
        schema: 1,
        profile,
        package: pkg,
    })
    .map_err(|_| MaintenanceError::new(ErrorKind::InvalidPackage, "manifest"))
}

fn archive_digest(mut file: &File) -> R<Digest> {
    let len = file.metadata()?.len();
    let invalid = || MaintenanceError::new(ErrorKind::InvalidPackage, "archive");
    if !(1..=package::MAX_ARCHIVE_BYTES).contains(&len) {
        return Err(invalid());
    }
    file.rewind()?;
    let mut hash = Sha256::new();
    if io::copy(&mut file.take(len), &mut hash)? != len {
        return Err(invalid());
    }
    Ok(Digest(hash.finalize().into()))
}

pub fn write_manifest(
    archive: &Path,
    out: &Path,
    target: String,
    tag: String,
    version: String,
) -> R<()> {
    let source = required(archive, Mode::Read).map_err(field("archive"))?;
    let spec = PackageSpec {
        archive_name: filename(archive)?.into(),
        tag,
        target,
        display_version: version,
        archive_sha256: archive_digest(source.file())?,
    };
    let pkg = package::inspect(source.file(), &spec)?;
    budget(&pkg, None)?;
    let bytes = manifest_bytes(&pkg)?;
    let dir = required(out.parent().ok_or_else(identity_error)?, Mode::Read)
        .map_err(field("manifest"))?;
    if !dir.empty()? {
        return Err(MaintenanceError::new(ErrorKind::Conflict, "manifest"));
    }
    let dest = fs::create(&dir, filename(out)?, false).map_err(field("manifest"))?;
    dest.file().write_all(&bytes)?;
    dest.file().sync_all()?;
    ensure(digest(dest.file())? == Digest(Sha256::digest(&bytes).into()))
}

fn init_from_setup(
    archive: &Path,
    manifest: &Path,
    uninstall: &Path,
    created: bool,
) -> R<Identity> {
    let invalid = || MaintenanceError::new(ErrorKind::InvalidPackage, "manifest");
    let app = required(&setup_app()?, Mode::Read)?;
    let input = required(manifest, Mode::Read).map_err(field("manifest"))?;
    let source = required(archive, Mode::Read).map_err(field("archive"))?;
    let mut bytes = Vec::new();
    input
        .file()
        .take(store::SLOT_BYTES as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() >= store::SLOT_BYTES {
        return Err(invalid());
    }
    // Use only the spec as a hint. Recompute the entire manifest from the pinned ZIP,
    // then require byte equality (including schema, profile, all member digests and order).
    let json: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let spec: PackageSpec =
        serde_json::from_value(json["package"]["spec"].clone()).map_err(|_| invalid())?;
    if spec.target != TARGET || spec.archive_name != filename(archive)? {
        return Err(invalid());
    }
    let pkg = package::inspect(source.file(), &spec)?;
    if manifest_bytes(&pkg)? != bytes {
        return Err(invalid());
    }
    let unpacked = budget(&pkg, None)?;
    let needed = unpacked
        + source.file().metadata()?.len()
        + 2 * store::SLOT_BYTES as u64
        + entries::RECEIPT_BYTES;
    if fs::free_space(&app)? < needed {
        return Err(MaintenanceError::new(ErrorKind::Capacity, "app"));
    }
    let owner = create_identity(&app, uninstall, &spec, created)?;
    let publish = || -> R<()> {
        #[cfg(ref_setup_fixture)]
        if owner.app
            == Path::new(env!("REF_SETUP_FIXTURE_ROOT"))
                .join("init-bound")
                .join("ref")
        {
            return Err(MaintenanceError::new(ErrorKind::Io, "state"));
        }
        let root = lock(&owner, true)?;
        let mut state = load(&root)?;
        let mut work = next_workspace(&root, &state, &spec)?;
        let mut zip = source.file();
        zip.rewind()?;
        io::copy(&mut zip, &mut work.archive)?;
        let pkg = inspect_work(&mut work)?;
        stage(&root, state.current.as_ref(), &mut work, &pkg)?;
        let id = work.tx_id;
        state.pending = Some(work.tx.clone());
        persist(&root, &mut state)?;
        drop(work);
        ensure(fs::only_children(&root.app, &[CONTROL])?)?;
        prove(apply(&root, id)?.decision == Decision::Committed)
    };
    publish().map_err(|e| e.bound(&owner))?;
    Ok(owner)
}

struct Tail {
    owner: Identity,
    _control: Node,
    _fixed: [Node; 4],
    record: Node,
    receipt: entries::PinnedReceipt,
    work: Option<Node>,
    slots: [Node; 2],
    writer: Node,
    run: Node,
}

fn reserve_tail(root: Locked, state: &State) -> R<Tail> {
    prove(load(&root)? == *state && state.phase == Phase::Removing)?;
    check_display(&root, state)?;
    let fixed = root.owner.pin_fixed(root.uninstalling)?;
    let receipt = entries::snapshot(&root, Mode::Modify)?;
    frozen(state, &receipt)?;
    let Locked {
        work,
        control,
        writer,
        run,
        owner,
        ..
    } = root;
    let Writer::Original(writer) = writer else {
        return Err(recovery());
    };
    let run = run.ok_or_else(recovery)?;
    for (lock, id) in [(&writer, owner.writer), (&run, owner.run)] {
        owner.check(lock, id, false)?;
        empty_lock(lock.file())?;
        fs::check_movable(lock)?;
    }
    let record = owner.checked("identity.json", owner.identity_file, false, Mode::Modify)?;
    fs::check_movable(&record)?;
    let bytes = serde_json::to_vec(&owner).map_err(|_| identity_error())?;
    let hash = Digest(Sha256::digest(&bytes).into());
    ensure(digest(record.file())? == hash)?;
    let reserve = |index: usize| -> R<Node> {
        let mode = if index == (state.seq % 2) as usize {
            Mode::TailSlot
        } else {
            Mode::Modify
        };
        let node = owner.checked(&format!("owner.{index}"), owner.slots[index], false, mode)?;
        fs::check_movable(&node)?;
        Ok(node)
    };
    let slots = [reserve(0)?, reserve(1)?];
    let work = if work.empty()? {
        drop(work);
        let dir = owner.checked("work", owner.work, true, Mode::Modify)?;
        fs::check_movable(&dir)?;
        prove(dir.empty()?)?;
        Some(dir)
    } else {
        None
    };
    let key = store::Key::existing(false)?;
    key.verify(&owner)?;
    key.anchors(owner.install_id, hash)?;
    prove(key.display()? == expected_display(&owner, state))?;
    ensure(fs::open(&owner.uninstaller.with_extension("msg"), Mode::Read)?.is_none())?;
    Ok(Tail {
        owner,
        _control: control,
        _fixed: fixed,
        record,
        receipt,
        work,
        slots,
        writer,
        run,
    })
}

// After this boundary, a partial teardown requires manual inspection.
fn finish_removed(tail: Tail) -> R<u32> {
    let kept = u32::from(tail.work.is_none());
    tail.receipt.finish()?;
    if let Some(work) = tail.work {
        fs::remove(work)?;
    }
    for slot in tail.slots {
        fs::remove(slot)?;
    }
    fs::remove(tail.run)?;
    fs::remove(tail.writer)?;
    fs::remove(tail.record)?;
    Ok(kept)
}

pub enum Action {
    Init {
        archive: PathBuf,
        manifest: PathBuf,
        uninstaller: PathBuf,
        created: bool,
    },
    Plan {
        added: bool,
        existed: bool,
        sep: bool,
    },
    Commit(bool),
    Shortcuts {
        desktop: bool,
        menu: bool,
    },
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
    let uninstalling = matches!(
        action,
        Action::Check | Action::RemovePlan | Action::RemoveExecute
    );
    let app = setup_app()?;
    fs::user_sid()?;
    let owner = if let Action::Init {
        archive,
        manifest,
        uninstaller,
        created,
    } = &action
    {
        init_from_setup(archive, manifest, uninstaller, *created)?
    } else {
        read_identity(&app, uninstalling)?
    };
    maintain_bound(&owner, action, uninstalling).map_err(|e| e.bound(&owner))
}

fn pin_gui(root: &Locked, state: &State) -> R<Node> {
    let path = fs::parse_rel("ref-gui.exe")?;
    let m = state.current()?;
    let item = m.items.get(&path).ok_or_else(recovery)?;
    let node = product(root, m, &path, Mode::Read)?.ok_or_else(recovery)?;
    prove(item.matches(&node)?)?;
    Ok(node)
}

fn maintain_bound(owner: &Identity, action: Action, uninstalling: bool) -> R<Report> {
    let mut report = Report {
        id: Some(owner.install_id),
        created: owner.created_app_dir,
        ..Report::default()
    };
    if matches!(action, Action::Init { .. }) {
        return Ok(report);
    }
    let mut root = acquire(owner, None, uninstalling)?;
    if uninstalling || matches!(action, Action::Recover) {
        root.exclusive_run()?;
    }
    let check = matches!(action, Action::Check);
    let mut state = load(&root).map_err(field("state"))?;
    let change = match action {
        Action::Check | Action::Read => EntryAction::Read,
        Action::Plan {
            added,
            existed,
            sep,
        } => EntryAction::Plan(entries::EntryFlags {
            added,
            existed,
            sep,
        }),
        Action::Commit(added) => EntryAction::Commit(added),
        Action::Shortcuts { desktop, menu } => EntryAction::Shortcuts {
            desktop,
            menu,
            verify_only: !state.entry_open,
        },
        Action::RemovePlan => {
            let flags = remove_plan(&root)?.confirmed;
            report.added = flags.added;
            report.existed = flags.existed;
            report.sep = flags.sep;
            report.pending = true;
            return Ok(report);
        }
        Action::RemoveExecute => {
            report.kept = remove_execute(root)?;
            return Ok(report);
        }
        Action::Recover => {
            recover(&root)?;
            state = load(&root)?;
            EntryAction::Read
        }
        Action::Init { .. } => return Err(identity_error()),
    };
    prove(state.phase != Phase::RemovedPayload)?;
    let receipt = if state.phase == Phase::Removing {
        prove(matches!(change, EntryAction::Read))?;
        check_display(&root, &state)?;
        let pinned = entries::snapshot(&root, Mode::Read)?;
        frozen(&state, &pinned)?;
        pinned.receipt
    } else if matches!(change, EntryAction::Read) {
        if check {
            check_removal(&root, &state)?;
        } else if state.phase == Phase::Ready {
            check_display(&root, &state)?;
        }
        let receipt = entries(&root, change)?;
        check_receipt(&state, &receipt)?;
        receipt
    } else {
        prove(
            state.phase == Phase::Ready
                && state.current()?.generation == 1
                && state.cache.is_none()
                && state.garbage.is_none(),
        )?;
        check_display(&root, &state)?;
        let seal = matches!(change, EntryAction::Shortcuts { .. });
        prove(state.entry_open || seal)?;
        let _gui = if seal {
            Some(pin_gui(&root, &state).map_err(field("state"))?)
        } else {
            None
        };
        prove(store::resync(&root).map_err(field("state"))? == state)?;
        let receipt = entries(&root, change)?;
        if seal {
            prove(receipt.sealed && receipt.intent.is_none())?;
            if state.entry_open {
                state.entry_open = false;
                persist(&root, &mut state).map_err(field("state"))?;
            }
            prove(store::resync(&root).map_err(field("state"))? == state)?;
        }
        receipt
    };
    report.added = receipt.confirmed.added;
    report.existed = receipt.confirmed.existed;
    report.sep = receipt.confirmed.sep;
    report.desktop = receipt.desktop();
    report.menu = receipt.menu();
    report.pending =
        state.phase != Phase::Ready || state.garbage.is_some() || receipt.intent.is_some();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_id(n: u8) -> FileId {
        FileId {
            volume: 1,
            id: [n; 16],
        }
    }

    fn test_file(n: u8) -> Item {
        Item::File(FileRec {
            id: test_id(n),
            bytes: 1,
            sha256: Digest([n; 32]),
        })
    }

    fn manifest(entries: &[(&str, Item)]) -> Manifest {
        Manifest {
            generation: 1,
            spec: PackageSpec {
                target: TARGET.into(),
                tag: "v1.0.0".into(),
                display_version: "1.0.0".into(),
                archive_name: format!("ref-all-v1.0.0-{TARGET}.zip"),
                archive_sha256: Digest([0; 32]),
            },
            items: entries
                .iter()
                .map(|(path, item)| (fs::parse_rel(path).unwrap(), item.clone()))
                .collect(),
        }
    }

    #[test]
    fn plan_matrix() {
        let old = manifest(&[
            ("keep", test_file(1)),
            ("ref.exe", test_file(2)),
            ("old", test_file(3)),
        ]);
        let new = manifest(&[
            ("keep", test_file(1)),
            ("ref.exe", test_file(4)),
            ("docs", Item::Dir(test_id(5))),
            ("docs/x", test_file(6)),
        ]);
        let ops = plan(Some(&old), &new).unwrap();
        let order = |forward| {
            positions(&ops, forward)
                .into_iter()
                .map(|idx| ops[idx].path.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(order(false), ["ref.exe", "old"]);
        assert_eq!(order(true), ["docs", "docs/x", "ref.exe"]);
        assert_eq!(plan(None, &new).unwrap().len(), 4);
        assert!(plan(Some(&old), &old).unwrap().is_empty());
        let dir = manifest(&[("old", Item::Dir(test_id(7)))]);
        assert!(plan(Some(&old), &dir).is_err());
        assert!(plan(Some(&dir), &old).is_err());
        assert!(plan(Some(&old), &manifest(&[("OLD", test_file(8))])).is_err());

        let (staged, prepared, committed) = transition();
        for state in [&staged, &prepared, &committed] {
            state.validate().unwrap();
        }
        prepared.follows(&staged).unwrap();
        committed.follows(&prepared).unwrap();
        let mut wrong = prepared.clone();
        wrong.pending.as_mut().unwrap().tx_id = Id([42; 16]);
        wrong.validate().unwrap();
        assert!(wrong.follows(&staged).is_err());
        let mut wrong = committed.clone();
        wrong.current.as_mut().unwrap().generation += 1;
        assert!(wrong.validate().is_err());
        assert!(wrong.follows(&prepared).is_err());
        let mut wrong = committed.clone();
        wrong.last.as_mut().unwrap().decision = Decision::RolledBack;
        assert!(wrong.validate().is_err());
        let mut wrong = staged.clone();
        wrong.pending.as_mut().unwrap().ops[0].absent = true;
        assert!(wrong.validate().is_err());
        let mut wrong = staged.clone();
        wrong.pending.as_mut().unwrap().ops.swap(0, 1);
        assert!(wrong.validate().is_err());
        let mut wrong = prepared.clone();
        wrong.seq += 2;
        assert!(wrong.follows(&staged).is_err());
    }

    fn transition() -> (State, State, State) {
        let new = manifest(&[
            ("ref.exe", test_file(1)),
            ("ref-web.exe", test_file(2)),
            ("ref-server.exe", test_file(3)),
            ("ref-gui.exe", test_file(4)),
        ]);
        let mut staged = State::initial(Id([17; 16]));
        staged.seq = 10;
        let tx = Txn {
            tx_id: Id([18; 16]),
            generation: 0,
            spec: new.spec.clone(),
            old_display: new.version().into(),
            directory: Some(test_id(5)),
            new: Some(test_id(6)),
            old: Some(test_id(7)),
            archive: Some(FileRec {
                id: test_id(8),
                bytes: 42,
                sha256: new.spec.archive_sha256,
            }),
            updater: None,
            ops: plan(None, &new).unwrap(),
            candidate: Some(new),
        };
        staged.pending = Some(tx.clone());
        let mut prepared = staged.clone();
        prepared.seq += 1;
        prepared.phase = Phase::Prepared;
        let mut committed = prepared.clone();
        committed.seq += 1;
        committed.phase = Phase::Committed;
        committed.entry_open = true;
        let mut tx = committed.pending.take().unwrap();
        committed.current = tx.candidate.take();
        committed.last = Some(tx.outcome(Decision::Committed, None));
        committed.garbage = Some(Garbage::Switch(tx));
        (staged, prepared, committed)
    }

    #[test]
    fn ready_gate() {
        let (staged, prepared, committed) = transition();
        let mut heavy = committed.clone();
        heavy.phase = Phase::Ready;
        heavy.seq += 1;
        heavy.follows(&committed).unwrap();
        for state in [&staged, &prepared, &committed, &heavy] {
            assert!(!state.ready());
        }
        let mut ready = heavy.clone();
        ready.seq += 1;
        ready.garbage = None;
        ready.follows(&heavy).unwrap();
        assert!(ready.ready() && check_update(&ready).is_ok());
        let mut sealed = ready.clone();
        sealed.seq += 1;
        sealed.entry_open = false;
        sealed.follows(&ready).unwrap();
        assert!(sealed.ready() && check_update(&sealed).is_ok());
        let mut reopened = ready;
        reopened.seq = sealed.seq + 1;
        assert!(reopened.follows(&sealed).is_err());
        sealed.phase = Phase::Preparing;
        assert!(!sealed.ready() && sealed.runnable() && sealed.validate().is_err());
        let mut a = test_id(1);
        a.volume = 1 << 53;
        assert_ne!(
            a,
            FileId {
                volume: a.volume + 1,
                ..a
            }
        );
    }

    #[test]
    fn remove_twice() {
        let (_, _, mut ready) = transition();
        ready.phase = Phase::Ready;
        ready.garbage = None;
        let mut removing = ready.clone();
        removing.seq += 1;
        removing.phase = Phase::Removing;
        removing.removal = Some(Removal {
            confirmed: entries::EntryFlags::default(),
            digest: Digest([1; 32]),
        });
        removing.validate().unwrap();
        removing.follows(&ready).unwrap();
        let mut removed = removing.clone();
        removed.phase = Phase::RemovedPayload;
        removed.seq += 1;
        removed.follows(&removing).unwrap();
        removed.removal.as_mut().unwrap().digest = Digest([2; 32]);
        assert!(removed.follows(&removing).is_err());
        removed.removal = removing.removal;
        removed.removal.as_mut().unwrap().confirmed.added = true;
        assert!(removed.follows(&removing).is_err());
        removed.removal = removing.removal;
        removed.current.as_mut().unwrap().items.clear();
        assert!(removed.follows(&removing).is_err());
        #[cfg(ref_setup_fixture)]
        let local = PathBuf::from(env!("REF_SETUP_FIXTURE_ROOT"));
        #[cfg(not(ref_setup_fixture))]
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

    #[cfg(ref_setup_fixture)]
    fn fixture_root() -> &'static Path {
        let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
        assert!(root.is_absolute() && root.parent().is_some());
        root
    }

    #[cfg(ref_setup_fixture)]
    fn overwrite(path: &Path, bytes: &[u8]) {
        let node = required(path, Mode::SlotWrite).unwrap();
        assert_eq!(node.file().metadata().unwrap().len(), bytes.len() as u64);
        node.file().write_all(bytes).unwrap();
        node.file().sync_all().unwrap();
        assert_eq!(digest(node.file()).unwrap().0, Sha256::digest(bytes)[..]);
    }

    #[cfg(ref_setup_fixture)]
    #[test]
    fn frozen_removal() {
        let app = fixture_root().join("frozen_removal").join("ref");
        let owner = identity(&app).unwrap();
        let path = owner.control_path().join("entries.json");
        let original = std::fs::read(&path).unwrap();
        let run = |action| maintain_bound(&owner, action, true);
        let report = run(Action::RemovePlan).unwrap();
        assert!(report.added && report.pending);
        let state = store::read(&owner).unwrap();
        assert_eq!(state.phase, Phase::Removing);
        let flags = state.removal.unwrap().confirmed;
        const FRAME: usize = 65536;
        // Build other valid histories using the real writer on this same fixture file.
        for other in [
            entries::EntryFlags::default(),
            entries::EntryFlags {
                sep: !flags.sep,
                ..flags
            },
        ] {
            let mut initial = original.clone();
            let end = initial.len() - 1;
            initial[FRAME..end].fill(b'\t');
            overwrite(&path, &initial);
            let root = lock(&owner, true).unwrap();
            entries(&root, EntryAction::Plan(other)).unwrap();
            entries(&root, EntryAction::Commit(other.added)).unwrap();
            let seal = EntryAction::Shortcuts {
                desktop: false,
                menu: false,
                verify_only: false,
            };
            entries(&root, seal).unwrap();
            let snapshot = entries::snapshot(&root, Mode::Read).unwrap();
            assert!(snapshot.receipt.sealed);
            assert_eq!(snapshot.receipt.confirmed, other);
            assert!(frozen(&state, &snapshot).is_err());
            drop(snapshot);
            drop(root);
            for action in [Action::Check, Action::RemovePlan, Action::RemoveExecute] {
                assert!(run(action).is_err());
                assert_eq!(store::read(&owner).unwrap(), state);
            }
        }
        let mut torn = original.clone();
        let end = torn.len() - 1;
        torn[3 * FRAME + 32..end].fill(b'\t');
        overwrite(&path, &torn);
        for action in [Action::Check, Action::RemovePlan, Action::RemoveExecute] {
            assert!(run(action).is_err());
        }
        overwrite(&path, &original);
        assert!(run(Action::Check).unwrap().added);
        assert!(run(Action::RemovePlan).unwrap().added);
        assert_eq!(store::read(&owner).unwrap(), state);
    }

    #[cfg(ref_setup_fixture)]
    fn fixture_zip(n: u8) -> (Node, PackageSpec) {
        let tag = format!("v0.0.{n}");
        let archive_name = format!("ref-all-{tag}-{TARGET}.zip");
        let zip = required(&fixture_root().join(&archive_name), Mode::Read).unwrap();
        let spec = PackageSpec {
            archive_sha256: archive_digest(zip.file()).unwrap(),
            tag,
            archive_name,
            display_version: format!("0.0.{n}"),
            target: TARGET.into(),
        };
        (zip, spec)
    }

    #[cfg(ref_setup_fixture)]
    fn assert_pair(owner: &Identity, expected: Phase) {
        let (zip, spec) = fixture_zip(1);
        let package = package::inspect(zip.file(), &spec).unwrap();
        let mut pair = Vec::new();
        for i in 0..2 {
            let node = owner
                .checked(&format!("owner.{i}"), owner.slots[i], false, Mode::Read)
                .unwrap();
            assert_eq!(node.file().metadata().unwrap().len(), 16 * 1024 * 1024);
            let mut raw = vec![0; 48];
            node.file().read_exact(&mut raw).unwrap();
            let word = |at| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
            assert_eq!(&raw[..8], b"REFOWN01");
            assert_eq!(word(8), 1);
            let phase = word(12);
            let seq = u64::from_le_bytes(raw[16..24].try_into().unwrap());
            assert!(seq > 0 && (seq - 1) % 2 == i as u64);
            assert_eq!(raw[24..40], owner.install_id.0);
            assert_eq!(word(44), 0);
            let len = word(40) as usize;
            assert!((1..=16 * 1024 * 1024 - 80).contains(&len));
            raw.resize(len + 80, 0);
            node.file().read_exact(&mut raw[48..]).unwrap();
            assert_eq!(raw[len + 48..], Sha256::digest(&raw[..len + 48])[..]);
            let data: serde_json::Value = serde_json::from_slice(&raw[48..len + 48]).unwrap();
            let state = store::decode(&raw, owner.install_id, i).unwrap().unwrap();
            assert_eq!(store::frame(&state).unwrap(), raw);
            assert_eq!(data["installId"], owner.install_id.to_string());
            assert_eq!(data["seq"], seq);
            assert_eq!(data["phase"], format!("{:?}", state.phase));
            assert_eq!(phase, state.phase as u32);
            let m = state.current().unwrap();
            assert_eq!(m.generation, 1);
            assert_eq!(m.spec, spec);
            for exe in ENTRIES {
                let file = package
                    .files
                    .iter()
                    .find(|f| f.path.as_str() == exe)
                    .unwrap();
                let Item::File(record) = &m.items[&file.path] else {
                    panic!("missing executable")
                };
                assert_eq!(record.sha256, file.sha256);
                assert!(
                    record
                        .matches(&required(&owner.app.join(exe), Mode::Read).unwrap())
                        .unwrap()
                );
            }
            pair.push(state);
        }
        pair.sort_by_key(|s| s.seq);
        assert_eq!(pair[1].seq, pair[0].seq + 1);
        assert_eq!(pair[1].phase, expected);
        assert_eq!(store::read(owner).unwrap(), pair[1]);
    }

    #[cfg(ref_setup_fixture)]
    fn evidence(app: &Path) -> (Vec<(FileId, Digest)>, String) {
        let mut facts = Vec::new();
        for name in ["identity.json", "owner.0", "owner.1", "entries.json"] {
            let path = app.join(CONTROL).join(name);
            let node = required(&path, Mode::Read).unwrap();
            facts.push((node.id(), digest(node.file()).unwrap()));
        }
        let sentinel = required(&app.join("docs/mine.txt"), Mode::Read).unwrap();
        facts.push((sentinel.id(), digest(sentinel.file()).unwrap()));
        (
            facts,
            store::Key::existing(false).unwrap().display().unwrap(),
        )
    }

    #[cfg(ref_setup_fixture)]
    static TRUSTED: std::sync::OnceLock<(Identity, Manifest)> = std::sync::OnceLock::new();

    #[cfg(ref_setup_fixture)]
    fn pin_probe(app: &Path) -> Vec<Node> {
        let (owner, m) = TRUSTED.get().unwrap();
        let mut pins = Vec::new();
        let (zip, spec) = fixture_zip(1);
        assert_eq!(spec, m.spec);
        let pkg = package::inspect(zip.file(), &spec).unwrap();
        for file in pkg.files {
            let name = file.path.as_str();
            if name != "ref-gui.exe" && !name.to_ascii_lowercase().ends_with(".dll") {
                continue;
            }
            let node = required(&app.join(name), Mode::Read).unwrap();
            assert_eq!(file.sha256, digest(node.file()).unwrap());
            if app == owner.app {
                assert_eq!(node.id(), m.items[&file.path].id());
            }
            pins.push(node);
        }
        assert!(
            pins.iter()
                .any(|node| node.path() == app.join("ref-gui.exe"))
        );
        pins
    }

    #[cfg(ref_setup_fixture)]
    fn assert_start(app: &Path, expected: i32) {
        let (owner, _) = TRUSTED.get().unwrap();
        let _pins = pin_probe(app);
        let before = evidence(&owner.app);
        let exe = app.join("ref-gui.exe");
        let result = match enter_product(&exe) {
            Ok(Some(guard)) => {
                assert_eq!(guard.owner(), owner);
                42
            }
            Ok(None) => 41,
            Err(_) => 40,
        };
        assert_eq!(result, expected);
        assert_eq!(evidence(&owner.app), before);
        let status = std::process::Command::new(exe)
            .current_dir(app)
            .arg("--report")
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(expected));
        assert_eq!(evidence(&owner.app), before);
        if expected != 40 {
            assert_eq!(identity(&owner.app).unwrap(), *owner);
        }
    }

    #[cfg(ref_setup_fixture)]
    fn identity_faults(owner: &Identity) {
        let before = evidence(&owner.app);
        let control = owner.control_path();
        let saved = fixture_root().join("generations").join("saved-original");
        for name in ["identity.json", "owner.0", "owner.1", "run.lock"] {
            let path = control.join(name);
            let original = required(&path, Mode::Read).unwrap().id();
            std::fs::rename(&path, &saved).unwrap();
            std::fs::copy(&saved, &path).unwrap();
            assert_ne!(required(&path, Mode::Read).unwrap().id(), original);
            assert_start(&owner.app, 40);
            std::fs::remove_file(&path).unwrap();
            std::fs::rename(&saved, &path).unwrap();
            assert_eq!(required(&path, Mode::Read).unwrap().id(), original);
        }
        let mut foreign = owner.clone();
        let digit = foreign.sid.pop().unwrap();
        foreign.sid.push(if digit == '1' { '2' } else { '1' });
        let path = control.join("identity.json");
        let key = store::Key::existing(true).unwrap();
        overwrite(&path, &serde_json::to_vec(&foreign).unwrap());
        key.fixture_anchor(&foreign).unwrap();
        assert_start(&owner.app, 40);
        overwrite(&path, &serde_json::to_vec(owner).unwrap());
        key.fixture_anchor(owner).unwrap();
        assert_eq!(evidence(&owner.app), before);
        assert_start(&owner.app, 42);
    }

    #[cfg(ref_setup_fixture)]
    fn uncertain_writes(owner: &Identity, zip: &Node, spec: &PackageSpec) {
        use store::SlotFault;

        for fault in [SlotFault::Write, SlotFault::Sync, SlotFault::Reread] {
            let root = lock(owner, true).unwrap();
            let before = load(&root).unwrap();
            let mut work = begin(&root, spec).unwrap();
            let mut input = zip.file();
            input.rewind().unwrap();
            io::copy(&mut input, &mut work.archive).unwrap();
            let work_dir = owner
                .control_path()
                .join("work")
                .join(work.tx_id.to_string());
            SlotFault::arm(fault);
            let Err(error) = prepare(&root, work) else {
                panic!("missed slot fault")
            };
            assert_eq!(error.kind, ErrorKind::Io);
            let uncertain = evidence(&owner.app);
            assert_eq!(recover(&root).unwrap_err().kind, ErrorKind::NeedsRecovery);
            assert_eq!(evidence(&owner.app), uncertain);
            drop(root);
            let root = lock(owner, true).unwrap();
            let active = load(&root).unwrap();
            if fault == SlotFault::Write {
                assert_eq!(active, before);
                let _ = std::fs::remove_dir_all(&work_dir);
            } else {
                assert_eq!(active.phase, Phase::Preparing);
                assert_eq!(recover(&root).unwrap().decision, Decision::Cancelled);
            }
            assert_eq!(load(&root).unwrap().current, before.current);
        }
    }
    #[cfg(ref_setup_fixture)]
    #[test]
    fn start_vectors() {
        use std::process::{Command, Stdio};

        let app = fixture_root().join("generations").join("ref");
        let owner = identity(&app).unwrap();
        let state = store::read(&owner).unwrap();
        TRUSTED
            .set((owner.clone(), state.current().unwrap().clone()))
            .unwrap();
        assert_pair(&owner, Phase::Ready);
        assert_start(&app, 42);
        {
            let _pins = pin_probe(&app);
            let mut child = Command::new(app.join("ref-gui.exe"))
                .arg("--hold")
                .current_dir(&app)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut signal = [0];
            child
                .stdout
                .take()
                .unwrap()
                .read_exact(&mut signal)
                .unwrap();
            assert_eq!(&signal, b"R");
            assert_start(&app, 42);
            assert!(lock(&owner, true).is_err());
            child.stdin.take().unwrap().write_all(b"Q").unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(42));
        }
        let exclusive = lock(&owner, true).unwrap();
        assert_start(&app, 40);
        drop(exclusive);
        let portable = fixture_root().join("ref-all-v0.0.1-".to_owned() + TARGET);
        assert_start(&portable, 41);
        assert!(!portable.join(CONTROL).try_exists().unwrap());
        identity_faults(&owner);
        let gui = app.join("ref-gui.exe");
        let saved = fixture_root().join("generations/saved-gui");
        let before = evidence(&app);
        std::fs::rename(&gui, &saved).unwrap();
        for replacement in [false, true] {
            if replacement {
                std::fs::copy(&saved, &gui).unwrap();
            }
            let action = Action::Shortcuts {
                desktop: false,
                menu: false,
            };
            let err = maintain_bound(&owner, action, false).unwrap_err();
            assert_eq!((err.kind, err.stage), (ErrorKind::NeedsRecovery, "state"));
            maintain_bound(&owner, Action::Check, true).unwrap();
            assert_eq!(evidence(&app), before);
        }
        std::fs::remove_file(&gui).unwrap();
        std::fs::rename(&saved, &gui).unwrap();
        let run = owner.control_path().join("run.lock");
        let mut file = File::options().write(true).open(&run).unwrap();
        file.write_all(b"unexpected").unwrap();
        file.sync_all().unwrap();
        drop(file);
        assert_start(&app, 40);
        let file = File::options().write(true).open(&run).unwrap();
        file.set_len(0).unwrap();
        file.sync_all().unwrap();
        drop(file);
        let (zip, spec) = fixture_zip(2);
        uncertain_writes(&owner, &zip, &spec);
        let mut root = lock(&owner, false).unwrap();
        let mut work = begin(&root, &spec).unwrap();
        assert_pair(&owner, Phase::Ready);
        assert_start(&app, 42);
        let mut input = zip.file();
        input.rewind().unwrap();
        io::copy(&mut input, &mut work.archive).unwrap();
        cache(&root, work).unwrap();
        assert_pair(&owner, Phase::Ready);
        assert_start(&app, 42);
        let cached = begin(&root, &spec).unwrap();
        assert!(cached.cached);
        let id = cached.tx_id;
        prepare(&root, cached).unwrap();
        assert_pair(&owner, Phase::Preparing);
        drop(root);
        assert_start(&app, 42);
        let writer = owner
            .checked("writer.lock", owner.writer, false, Mode::Exclusive)
            .unwrap();
        assert_start(&app, 42);
        drop(writer);
        root = lock(&owner, true).unwrap();
        let mut prepared = store::resync(&root).unwrap();
        check_intent(&root, &prepared, id).unwrap();
        prepared.phase = Phase::Prepared;
        persist(&root, &mut prepared).unwrap();
        drop(root);
        assert_pair(&owner, Phase::Prepared);
        assert_start(&app, 40);
        let index = (prepared.seq - 1) % 2;
        let slot = owner.control_path().join(format!("owner.{index}"));
        let original = std::fs::read(&slot).unwrap();
        let mut lie = original.clone();
        assert_eq!(&lie[12..16], &4u32.to_le_bytes());
        lie[12..16].copy_from_slice(&2u32.to_le_bytes());
        let end = 48 + u32::from_le_bytes(lie[40..44].try_into().unwrap()) as usize;
        let sum = Sha256::digest(&lie[..end]);
        lie[end..end + 32].copy_from_slice(&sum);
        overwrite(&slot, &lie);
        assert_eq!(Sha256::digest(&lie[..end])[..], lie[end..end + 32]);
        assert_start(&app, 40);
        overwrite(&slot, &original);
        assert_pair(&owner, Phase::Prepared);
        let root = lock(&owner, true).unwrap();
        for _ in 0..2 {
            let result = recover(&root).unwrap();
            assert_eq!((result.tx_id, result.decision), (id, Decision::RolledBack));
            assert!(load(&root).unwrap().garbage.is_none());
        }
        drop(root);
        assert_pair(&owner, Phase::Ready);
        assert_start(&app, 42);
    }

    #[test]
    fn reserve_before_staging() {
        let old = manifest(&[("ref-server.exe", test_file(7))]);
        assert_eq!(stage_bytes(10, None).unwrap(), 10);
        assert_eq!(stage_bytes(10, Some(&old)).unwrap(), 11);
        assert!(stage_bytes(u64::MAX, Some(&old)).is_err());
        let prefix = format!("{}/", "文".repeat(240)).repeat(4);
        let dirs = (0..4000)
            .map(|n| fs::parse_rel(&format!("{prefix}{n}")).unwrap())
            .collect();
        let pkg = Package {
            spec: old.spec.clone(),
            dirs,
            files: vec![],
        };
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
