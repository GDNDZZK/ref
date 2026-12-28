//! Cold collection only. Never infer liveness from a file's mtime or from
//! the loaded session window. A skipped pass is preferable to a guess.
use super::*;
use crate::stash::StashedResume;
use crate::update::resume::UpdateResume;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

const GRACE: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_RECORDS: usize = 100_000;
const MAX_MANIFEST: u64 = 16 << 20;
const MAX_ROW: usize = 128 << 20;

fn require(ok: bool) -> Result<(), Failure> {
    ok.then_some(()).ok_or(Unavailable)
}

fn identity(db: &Connection) -> Result<(String, bool), Failure> {
    let (id, bound): (String, i64) = db
        .query_row(
            "SELECT id, bound FROM attachment_store
             WHERE singleton=1 AND (SELECT count(*) FROM attachment_store)=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| Unavailable)?;
    require(hex(&id, 32) && matches!(bound, 0 | 1))?;
    Ok((id, bound == 1))
}

impl Depot {
    pub(crate) fn matches_database(&self, db: &Connection) -> bool {
        matches!(identity(db), Ok((id, true)) if id == self.identity)
    }
}

fn attach(
    db: &Connection,
    lease: fs::Entry,
    root: Arc<fs::Dir>,
    exclusive: bool,
) -> Result<Depot, Failure> {
    #[cfg(unix)]
    root.lock_root(exclusive)?;
    #[cfg(windows)]
    let _ = exclusive;
    let (identity, bound) = identity(db)?;
    require(bound)?;
    let marker = root.open(".store-id")?.id;
    let depot = Depot {
        root,
        lease,
        marker,
        identity,
    };
    depot.check()?;
    Ok(depot)
}

fn initialize(data: &Arc<fs::Dir>, lease: &fs::Entry, db: &Connection) -> Result<(), Failure> {
    let tx =
        Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|_| Unavailable)?;
    let (id, bound) = identity(&tx)?;
    lease.verify()?;
    if !bound {
        let root = fs::open_root(data, true)?;
        // The only resumable interruption is a durable matching marker with
        // no other state. A bound database never reaches the create path.
        let mut marked = false;
        for e in root.entries()? {
            require(e? == ".store-id")?;
            marked = true;
        }
        if !marked {
            use std::io::Write;
            root.guarded_stage(".store-id", |f| f.write_all(id.as_bytes()), |allowed| {
                lease.verify()?;
                let (current, bound) = identity(&tx)?;
                require(!bound && current == id)?;
                let mut entries = root.entries()?;
                require(entries.next().transpose()?.as_deref() == allowed)?;
                require(entries.next().is_none())
            })?;
        }
        require(root.open(".store-id")?.read(32)? == id.as_bytes())?;
        root.sync()?;
        lease.verify()?;
        let changed = tx
            .execute(
                "UPDATE attachment_store SET bound=1 WHERE singleton=1 AND id=? AND bound=0",
                [&id],
            )
            .map_err(|_| Unavailable)?;
        require(changed == 1)?;
    }
    tx.commit().map_err(|_| Unavailable)
}

pub(crate) fn open(
    data_dir: &Path,
    db: &Connection,
    allow_gc: bool,
) -> Result<Arc<Depot>, Failure> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|t| i64::try_from(t.as_millis()).ok())
        .unwrap_or(0);
    open_at(data_dir, db, allow_gc, now)
}

pub(super) fn open_at(
    data_dir: &Path,
    db: &Connection,
    allow_gc: bool,
    now: i64,
) -> Result<Arc<Depot>, Failure> {
    let data = fs::data_dir(data_dir)?;
    let mut expected = None;
    match fs::lock(&data, fs::LEASE, true) {
        Ok(lease) => {
            if !identity(db)?.1 {
                db.pragma_update(None, "synchronous", "FULL").map_err(|_| Unavailable)?;
                let initialized = initialize(&data, &lease, db);
                db.pragma_update(None, "synchronous", "NORMAL").map_err(|_| Unavailable)?;
                initialized?;
            }
            let depot = attach(db, lease, fs::open_root(&data, false)?, true)?;
            expected = Some((depot.lease.id, depot.root.id(), depot.marker));
            if allow_gc {
                // Do not spend the startup budget waiting for a DB writer.
                let previous: u64 = db
                    .pragma_query_value(None, "busy_timeout", |row| row.get(0))
                    .map_err(|_| Unavailable)?;
                db.busy_timeout(Duration::ZERO).map_err(|_| Unavailable)?;
                let result = sweep(&depot, db, now);
                db.busy_timeout(Duration::from_millis(previous))
                    .map_err(|_| Unavailable)?;
                if result.is_err() {
                    tracing::warn!("attachment cleanup incomplete; retaining unverified objects");
                }
            }
        }
        Err(Busy) => {} // Another live store or startup: wait shared, never sweep.
        Err(e) => return Err(e),
    }
    let lease = fs::lock(&data, fs::LEASE, false)?;
    let depot = attach(db, lease, fs::open_root(&data, false)?, false)?;
    if let Some(ids) = expected {
        require(ids == (depot.lease.id, depot.root.id(), depot.marker))?;
    }
    Ok(Arc::new(depot))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    sid: String,
    mid: String,
    part: usize,
    image: ImageData,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    store: String,
    created: i64,
    from: String,
    to: String,
    bindings: Vec<Binding>,
}

fn bindings(resume: &UpdateResume) -> Result<Vec<Binding>, Failure> {
    let mut bindings = Vec::new();
    for s in &resume.sessions {
        for m in &s.queue {
            for (part, image) in human_images(m) {
                if let Some(key) = Key::parse(image)? {
                    require(bindings.len() < MAX_RECORDS)?;
                    bindings.push(Binding {
                        sid: s.id.clone(),
                        mid: m.id.clone(),
                        part,
                        image: key.stub(),
                    });
                }
            }
        }
    }
    bindings.sort_by(|a, b| (&a.sid, &a.mid, a.part).cmp(&(&b.sid, &b.mid, b.part)));
    Ok(bindings)
}

fn handoff(store: &Store, resume: &UpdateResume, retire: bool) -> Result<(), Failure> {
    let bindings = bindings(resume)?;
    if bindings.is_empty() {
        return Ok(());
    }
    let depot = store.attachments().map_err(|_| Unavailable)?;
    let manifest = Manifest {
        store: depot.identity.clone(),
        created: resume.created_at_ms,
        from: resume.updated_from.clone(),
        to: resume.updated_to.clone(),
        bindings,
    };
    let bytes = serde_json::to_vec(&manifest).map_err(|_| Unavailable)?;
    require(bytes.len() as u64 <= MAX_MANIFEST)?;
    let name = digest(&bytes);
    // Flush isn't a save receipt. Verify the persisted message and exact
    // human part for *every* binding, or leave this manifest indefinitely.
    if retire {
        for b in &manifest.bindings {
            let m = store
                .load_message(&b.sid, &b.mid)
                .map_err(|_| Unavailable)?
                .ok_or(Unavailable)?;
            require(m.id == b.mid && human_images(&m).any(|(p, i)| p == b.part && *i == b.image))?;
        }
    }
    let writer = depot.writer()?;
    let dir = depot.root.child(".handoff", !retire)?;
    let entry = match dir.open(&name) {
        Ok(entry) => entry,
        Err(Missing) if !retire => {
            writer.verify()?;
            depot.check()?;
            dir.publish(&name, &bytes, || {
                writer.verify()?;
                depot.check()
            })?;
            dir.open(&name)?
        }
        Err(e) => return Err(e),
    };
    require(entry.read(MAX_MANIFEST)? == bytes)?;
    writer.verify()?;
    depot.check()?;
    if retire {
        entry.remove(|| {
            writer.verify()?;
            depot.check()
        })?;
    }
    Ok(())
}

pub(crate) fn pin_handoff(store: &Store, resume: &UpdateResume) -> Result<(), String> {
    handoff(store, resume, false).map_err(Failure::message)
}

pub(crate) fn retire_handoff(store: &Store, resume: &UpdateResume) -> Result<(), String> {
    handoff(store, resume, true).map_err(Failure::message)
}

struct Budget {
    deadline: Instant,
    rows: usize,
    files: usize,
}

impl Budget {
    fn check(&self) -> Result<(), Failure> {
        require(
            self.rows <= MAX_RECORDS && self.files <= MAX_RECORDS && Instant::now() < self.deadline,
        )
    }

    fn name(&mut self, entry: Result<String, Failure>) -> Result<String, Failure> {
        self.files += 1;
        self.check()?;
        entry
    }
}

fn collect(m: &Message, keep: &mut HashSet<String>) -> Result<(), Failure> {
    for (_, img) in human_images(m) {
        if let Some(key) = Key::parse(img)? {
            keep.insert(key.hex);
            require(keep.len() <= MAX_RECORDS)?;
        }
    }
    Ok(())
}

fn roots(depot: &Depot, db: &Connection, budget: &mut Budget) -> Result<HashSet<String>, Failure> {
    let mut keep = HashSet::new();
    for (query, stash) in [
        ("SELECT data FROM messages", false),
        ("SELECT stashed_resume FROM sessions WHERE stashed_resume IS NOT NULL", true),
    ] {
        let mut stmt = db.prepare(query).map_err(|_| Unavailable)?;
        let mut rows = stmt.query([]).map_err(|_| Unavailable)?;
        while let Some(row) = rows.next().map_err(|_| Unavailable)? {
            budget.rows += 1;
            budget.check()?;
            let raw = row.get_ref(0).map_err(|_| Unavailable)?.as_str().map_err(|_| Unavailable)?;
            require(raw.len() <= MAX_ROW)?;
            if stash {
                let resume: StashedResume = serde_json::from_str(raw).map_err(|_| Unavailable)?;
                for m in &resume.pending_queue {
                    collect(m, &mut keep)?;
                }
            } else {
                let m: Message = serde_json::from_str(raw).map_err(|_| Unavailable)?;
                collect(&m, &mut keep)?;
            }
        }
    }
    let dir = match depot.root.child(".handoff", false) {
        Ok(dir) => dir,
        Err(Missing) => return Ok(keep),
        Err(e) => return Err(e),
    };
    for entry in dir.entries()? {
        let name = budget.name(entry)?;
        require(hex(&name, 64))?;
        let bytes = dir.open(&name)?.read(MAX_MANIFEST)?;
        require(digest(&bytes) == name)?;
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| Unavailable)?;
        require(manifest.store == depot.identity && !manifest.bindings.is_empty())?;
        for b in manifest.bindings {
            require(!b.sid.is_empty() && !b.mid.is_empty())?;
            keep.insert(Key::parse(&b.image)?.ok_or(Unavailable)?.hex);
            require(keep.len() <= MAX_RECORDS)?;
        }
    }
    Ok(keep)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    store: String,
    hex: String,
    lease: fs::Id,
    root: fs::Id,
    marker: fs::Id,
    file: fs::Id,
    since: i64,
}

pub(super) fn forget(
    depot: &Depot,
    name: &str,
    check: impl Fn() -> Result<(), Failure>,
) -> Result<(), Failure> {
    // A new send can reuse an object even if it is unreferenced again by
    // next startup. Cancel its old candidate before accepting the new ref.
    match depot.root.child(".gc", false).and_then(|d| d.open(name)) {
        Err(Missing) => Ok(()),
        Ok(entry) => {
            let mark: Candidate =
                serde_json::from_slice(&entry.read(1024)?).map_err(|_| Unavailable)?;
            require(mark.hex == name && mark.store == depot.identity)?;
            entry.remove(check)
        }
        Err(e) => Err(e),
    }
}

struct Object {
    key: Key,
    file: fs::Id,
}

impl Object {
    fn checked(&self, depot: &Depot) -> Result<fs::Entry, Failure> {
        let hex = &self.key.hex;
        let dir = fs::shard(&depot.root, &hex[..2], &hex[2..4], false)?;
        let file = dir.open(&self.key.leaf())?;
        require(file.id == self.file)?;
        self.key.verify(&file)?;
        Ok(file)
    }
}

#[derive(Default)]
struct Inventory {
    objects: Vec<Object>,
    scratch: Vec<(String, String, String, fs::Id)>,
}

fn inventory(depot: &Depot, budget: &mut Budget) -> Result<Inventory, Failure> {
    let mut items = Inventory::default();
    for entry in depot.root.entries()? {
        let first = budget.name(entry)?;
        if !hex(&first, 2) {
            continue;
        }
        let parent = depot.root.child(&first, false)?;
        for entry in parent.entries()? {
            let second = budget.name(entry)?;
            if !hex(&second, 2) {
                continue;
            }
            let dir = fs::shard(&depot.root, &first, &second, false)?;
            for entry in dir.entries()? {
                let leaf = budget.name(entry)?;
                if let Some(id) = digest_from_parts(&first, &second, &leaf) {
                    let ext = leaf.split_once('.').ok_or(Damaged)?.1;
                    let mime = FORMATS.iter().find(|f| f.1 == ext).ok_or(Damaged)?.0;
                    let file = dir.open(&leaf)?;
                    let size = file.len()?;
                    require((1..=MAX_BYTES as u64).contains(&size))?;
                    let key = Key { hex: id, mime: mime.into(), size };
                    items.objects.push(Object { key, file: file.id });
                } else if leaf.strip_prefix(".tmp-").is_some_and(|s| hex(s, 32)) {
                    let file = dir.scratch(&leaf)?;
                    items.scratch.push((first.clone(), second.clone(), leaf, file.id));
                }
            }
        }
    }
    Ok(items)
}

fn sweep(depot: &Depot, db: &Connection, now: i64) -> Result<(), Failure> {
    let mut budget = Budget {
        deadline: Instant::now() + Duration::from_secs(2), rows: 0, files: 0,
    };
    depot.check()?;
    require(now > 0 && depot.matches_database(db))?;
    let items = inventory(depot, &mut budget)?;
    if items.objects.is_empty() && items.scratch.is_empty() {
        return Ok(());
    }
    // Also fence DB writers (including a store degraded to text-only).
    let tx =
        Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|_| Unavailable)?;
    require(depot.matches_database(&tx))?;
    let keep = roots(depot, &tx, &mut budget)?;
    let gc = depot.root.child(".gc", true)?;
    let mut clocks = Vec::new();
    let mut marks = BTreeMap::new();
    for entry in gc.entries()? {
        let name = budget.name(entry)?;
        if let Some(t) = name.strip_prefix("clock-") {
            let last: i64 = t.parse().map_err(|_| Unavailable)?;
            require(last > 0 && now >= last && t == last.to_string())?;
            require(gc.open(&name)?.read(32)? == depot.identity.as_bytes())?;
            clocks.push(name);
        } else {
            require(hex(&name, 64))?;
            let bytes = gc.open(&name)?.read(1024)?;
            let mark: Candidate = serde_json::from_slice(&bytes).map_err(|_| Unavailable)?;
            require(
                mark.store == depot.identity
                    && mark.hex == name
                    && (1..=now).contains(&mark.since),
            )?;
            marks.insert(name, mark);
        }
    }
    let mut delete = Vec::new();
    let mut add = Vec::new();
    for item in &items.objects {
        budget.check()?;
        let name = &item.key.hex;
        if keep.contains(name) {
            continue;
        }
        // Never even nominate a damaged object. No removals before the full
        // reference, inventory, candidate and budget checks have succeeded.
        item.checked(depot)?;
        if let Some(mark) = marks.get(name).filter(|m| {
            m.file == item.file
                && m.lease == depot.lease.id
                && m.root == depot.root.id()
                && m.marker == depot.marker
                && !clocks.is_empty()
        }) {
            if now - mark.since >= GRACE {
                delete.push(item);
            }
            marks.remove(name);
        } else {
            add.push(Candidate {
                store: depot.identity.clone(),
                hex: name.clone(),
                lease: depot.lease.id,
                root: depot.root.id(),
                marker: depot.marker,
                file: item.file,
                since: now,
            });
        }
    }
    budget.check()?;
    depot.check()?;
    let clock = format!("clock-{now}");
    let check = || {
        depot.check()?;
        require(depot.matches_database(&tx))?;
        budget.check()
    };
    if !clocks.contains(&clock) {
        gc.publish(&clock, depot.identity.as_bytes(), check)?;
    }
    for name in clocks.into_iter().filter(|n| *n != clock) {
        gc.open(&name)?.remove(check)?;
    }
    for name in marks.keys() {
        budget.check()?;
        depot.check()?;
        forget(depot, name, check)?;
    }
    for mark in add {
        budget.check()?;
        depot.check()?;
        gc.publish(&mark.hex, &serde_json::to_vec(&mark).map_err(|_| Unavailable)?, check)?;
    }
    for item in delete {
        budget.check()?;
        let file = item.checked(depot)?;
        depot.check()?;
        budget.check()?;
        file.remove(check)?;
        forget(depot, &item.key.hex, check)?;
    }
    for (first, second, name, id) in items.scratch {
        budget.check()?;
        let dir = fs::shard(&depot.root, &first, &second, false)?;
        let file = dir.scratch(&name)?;
        require(file.id == id)?;
        depot.check()?;
        budget.check()?;
        file.remove(check)?;
    }
    tx.commit().map_err(|_| Unavailable)
}
