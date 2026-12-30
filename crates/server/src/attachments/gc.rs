//! Cold collection only. Never infer liveness from a file's mtime or from
//! the loaded session window. A skipped pass is preferable to a guess.
use super::*;
use crate::stash::StashedResume;
use crate::update::resume::{Claimed, Scope, UpdateResume};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};
#[cfg(all(test, windows))]
use super::tests::depot_probe::{self as dp, Part as P, Phase as D, Site as S};

const GRACE: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_RECORDS: usize = 100_000;
const MAX_MANIFEST: u64 = 16 << 20;
const MAX_ROW: usize = 128 << 20;

fn require(ok: bool) -> Result<(), Failure> {
    ok.then_some(()).ok_or(Unavailable)
}

fn identity(db: &Connection) -> Result<(String, bool), Failure> {
    #[cfg(all(test, windows))] dp::point(P::Sql, S::Query);
    let (id, bound): (String, i64) = db
        .query_row(
            "SELECT id, bound FROM attachment_store
             WHERE singleton=1 AND (SELECT count(*) FROM attachment_store)=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| Unavailable)?;
    #[cfg(all(test, windows))] dp::at(S::Shape);
    require(hex(&id, 32) && matches!(bound, 0 | 1))?;
    #[cfg(all(test, windows))] dp::at(S::Bound);
    Ok((id, bound == 1))
}

impl Depot {
    pub(crate) fn matches_database(&self, db: &Connection) -> bool {
        matches!(identity(db), Ok((id, true)) if {
            #[cfg(all(test, windows))] dp::at(S::Database);
            id == self.identity
        })
    }
}

pub(crate) struct Lease {
    entry: fs::Entry,
    data: Arc<fs::Dir>,
    exclusive: bool,
}

impl Lease {
    fn acquire(data: &Arc<fs::Dir>, exclusive: bool) -> Result<Arc<Self>, Failure> {
        #[cfg(unix)]
        data.lock_root(exclusive)?;
        let entry = fs::lock(data, fs::LEASE, exclusive)?;
        Ok(Arc::new(Self { entry, data: data.clone(), exclusive }))
    }

    pub(super) fn verify(&self) -> Result<(), Failure> {
        #[cfg(all(test, windows))] dp::point(P::Lease, S::Verify);
        self.data.verify()?;
        self.entry.verify()
    }
}

pub(crate) enum Opened {
    Shared { lease: Arc<Lease>, depot: Option<Arc<Depot>> },
    TextOnly,
}

impl Opened {
    pub(crate) fn shared(&self) -> bool {
        matches!(self, Self::Shared { .. })
    }

    pub(crate) fn checkout(&self, db: &Connection) -> Option<&Arc<Depot>> {
        match self {
            Self::Shared { lease, depot: Some(d) }
                if {
                    #[cfg(all(test, windows))]
                    { dp::enter(D::Checkout); dp::point(P::Depot, S::Pointer); }
                    Arc::ptr_eq(lease, &d.lease)
                } && d.matches_database(db) && d.check().is_ok() => Some(d),
            _ => None,
        }
    }
}

fn attach(db: &Connection, lease: Arc<Lease>, root: Arc<fs::Dir>) -> Result<Depot, Failure> {
    #[cfg(unix)]
    root.lock_root(lease.exclusive)?;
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

fn initialize(data: &Arc<fs::Dir>, lease: &Lease, db: &Connection) -> Result<(), Failure> {
    #[cfg(all(test, windows))] dp::point(P::Lease, S::Exclusive);
    require(lease.exclusive)?;
    let root = fs::open_root(data, true)?;
    #[cfg(unix)]
    root.lock_root(true)?;
    #[cfg(all(test, windows))] dp::point(P::Sql, S::Begin);
    let tx =
        Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|_| Unavailable)?;
    let (id, bound) = identity(&tx)?;
    lease.verify()?;
    if !bound {
        // The only resumable interruption is a durable matching marker with
        // no other state. A bound database never reaches the create path.
        let mut marked = false;
        for e in root.entries()? {
            require(e? == {
                #[cfg(all(test, windows))] dp::point(P::Scan, S::Unexpected);
                ".store-id"
            })?;
            marked = true;
        }
        if !marked {
            use std::io::Write;
            root.guarded_stage(".store-id", |f| f.write_all(id.as_bytes()), |allowed| {
                lease.verify()?;
                let (current, bound) = identity(&tx)?;
                #[cfg(all(test, windows))] dp::point(P::Guard, S::Guardid);
                require(!bound && current == id)?;
                let mut entries = root.entries()?;
                require(entries.next().transpose()?.as_deref() == {
                    #[cfg(all(test, windows))] dp::point(P::Guard, S::First);
                    allowed
                })?;
                require({
                    let absent = entries.next().is_none();
                    #[cfg(all(test, windows))] dp::point(P::Guard, S::Extra);
                    absent
                })
            })?;
        }
        let marker = root.open(".store-id")?;
        require(marker.read(32)? == {
            #[cfg(all(test, windows))] dp::point(P::Marker, S::Content);
            id.as_bytes()
        })?;
        if marked {
            marker.resync()?;
        }
        data.sync()?;
        root.sync()?;
        lease.verify()?;
        #[cfg(all(test, windows))] dp::point(P::Sql, S::Update);
        let changed = tx
            .execute(
                "UPDATE attachment_store SET bound=1 WHERE singleton=1 AND id=? AND bound=0",
                [&id],
            )
            .map_err(|_| Unavailable)?;
        #[cfg(all(test, windows))] dp::at(S::Rows);
        require(changed == 1)?;
    }
    #[cfg(all(test, windows))] dp::point(P::Sql, S::Commit);
    tx.commit().map_err(|_| Unavailable)
}

pub(crate) fn open(
    data_dir: &Path,
    db: &Connection,
    allow_gc: bool,
) -> Result<Opened, Failure> {
    #[cfg(test)]
    let (_, wall) = clock_pair();
    #[cfg(not(test))]
    let wall = std::time::SystemTime::now();
    let now = wall
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|t| i64::try_from(t.as_millis()).ok())
        .unwrap_or(0);
    open_inner(data_dir, db, allow_gc, now)
}

#[cfg(test)]

pub(super) fn open_at(
    data_dir: &Path,
    db: &Connection,
    allow_gc: bool,
    now: i64,
) -> Result<Opened, Failure> {
    probe(now, &[], || open(data_dir, db, allow_gc)).0
}

fn open_inner(data_dir: &Path, db: &Connection, allow_gc: bool, now: i64) -> Result<Opened, Failure> {
    #[cfg(all(test, windows))] dp::enter(D::Data1);
    let first = fs::data_dir(data_dir);
    #[cfg(all(test, windows))]
    if let Err(e) = &first { dp::failure(e); }
    let Ok(data) = first else {
        return Ok(Opened::TextOnly);
    };
    let data_id = data.id();
    let mut expected = None;
    let mut disabled = false;
    #[cfg(test)]
    at_phase(Phase::BeforeLease);
    #[cfg(all(test, windows))] dp::enter(D::Xlock);
    #[cfg(all(test, windows))] let mut initialization = None;
    let exclusive = Lease::acquire(&data, true);
    #[cfg(all(test, windows))]
    if let Err(e) = &exclusive { dp::failure(e); }
    if let Ok(lease) = exclusive {
        #[cfg(all(test, windows))] dp::enter(D::Init);
        if matches!(identity(db), Ok((_, false))) {
            #[cfg(all(test, windows))]
            { dp::enter(D::Settings); dp::point(P::Sql, S::Previous); }
            let previous: i64 = db.pragma_query_value(None, "synchronous", |r| r.get(0))
                .map_err(|_| Unavailable)?;
            #[cfg(all(test, windows))] dp::at(S::Full);
            db.pragma_update(None, "synchronous", "FULL").map_err(|_| Unavailable)?;
            #[cfg(all(test, windows))] dp::enter(D::Init);
            let initialized = initialize(&data, &lease, db);
            #[cfg(all(test, windows))]
            if let Err(e) = &initialized {
                dp::failure(e);
                initialization = dp::snapshot();
            }
            disabled = initialized.is_err();
            #[cfg(all(test, windows))]
            { dp::enter(D::Settings); dp::point(P::Sql, S::Restore); }
            db.pragma_update(None, "synchronous", previous).map_err(|_| Unavailable)?;
        }
        #[cfg(all(test, windows))] dp::enter(D::Xattach);
        let attached = fs::open_root(&data, false).and_then(|root| attach(db, lease, root));
        #[cfg(all(test, windows))]
        if let Err(e) = &attached { dp::failure(e); }
        if let Ok(depot) = attached {
            expected = Some(depot.binding());
            if allow_gc && !disabled {
                #[cfg(all(test, windows))]
                { dp::enter(D::Settings); dp::point(P::Sql, S::Readbusy); }
                let previous: u64 = db.pragma_query_value(None, "busy_timeout", |r| r.get(0))
                    .map_err(|_| Unavailable)?;
                #[cfg(all(test, windows))] dp::at(S::Zero);
                db.busy_timeout(Duration::ZERO).map_err(|_| Unavailable)?;
                let result = sweep(&depot, db, now);
                #[cfg(test)]
                at_phase(Phase::Finish);
                #[cfg(all(test, windows))] dp::point(P::Sql, S::Reset);
                db.busy_timeout(Duration::from_millis(previous)).map_err(|_| Unavailable)?;
                match result {
                    Ok(SweepOutcome::Complete | SweepOutcome::Removed) => {}
                    Ok(SweepOutcome::RemovalUnknown) => tracing::warn!("attachment removal uncertain"),
                    _ => tracing::warn!("attachment cleanup deferred"),
                }
            }
        } else {
            disabled = true;
        }
    }
    // Never downgrade an open file description or lend references in this gap.
    #[cfg(all(test, windows))]
    let preceding = initialization.or_else(dp::snapshot);
    drop(data);
    let until = Instant::now() + Duration::from_secs(3);
    let lease = loop {
        #[cfg(all(test, windows))] dp::enter(D::Data2);
        let second = fs::data_dir(data_dir);
        #[cfg(all(test, windows))]
        if let Err(e) = &second { dp::failure(e); }
        let Ok(data) = second else { return Ok(Opened::TextOnly) };
        #[cfg(all(test, windows))] dp::point(P::Depot, S::Dataid);
        if data.id() != data_id {
            return Ok(Opened::TextOnly);
        }
        #[cfg(all(test, windows))] dp::enter(D::Slock);
        match Lease::acquire(&data, false) {
            Ok(lease) => break lease,
            Err(Busy) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            Err(_e) => {
                #[cfg(all(test, windows))]
                { dp::failure(&_e); dp::prior(preceding); }
                return Ok(Opened::TextOnly);
            }
        }
    };
    let depot = if disabled {
        #[cfg(all(test, windows))] dp::restore(preceding);
        None
    } else {
        #[cfg(all(test, windows))] dp::enter(D::Sattach);
        let attached = fs::open_root(&lease.data, false).and_then(|root| attach(db, lease.clone(), root));
        #[cfg(all(test, windows))]
        if let Err(e) = &attached { dp::failure(e); }
        attached.ok().filter(|d| expected.is_none_or(|binding| {
            #[cfg(all(test, windows))]
            { dp::enter(D::Binding); dp::point(P::Depot, S::Binding); }
            binding == d.binding()
        })).map(Arc::new)
    };
    Ok(Opened::Shared { lease, depot })
}

impl Depot {
    fn binding(&self) -> (fs::Id, fs::Id, fs::Id, String) {
        (self.lease.entry.id, self.root.id(), self.marker, self.identity.clone())
    }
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
    scope: Scope,
    payload: String,
    store: String,
    created: i64,
    from: String,
    to: String,
    bindings: Vec<Binding>,
}

fn bindings(resume: &UpdateResume) -> Result<Vec<Binding>, Failure> {
    let mut bindings = Vec::new();
    let mut sessions = HashSet::new();
    let mut messages = HashSet::new();
    for s in &resume.sessions {
        require(crate::store::valid_id(&s.id) && sessions.insert(&s.id))?;
        for m in &s.queue {
            require(crate::store::valid_id(&m.id) && messages.insert(&m.id))?;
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

struct Payload {
    sha: Sha256,
    remaining: usize,
}

impl std::io::Write for Payload {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.remaining = self.remaining.checked_sub(bytes.len()).ok_or(std::io::ErrorKind::InvalidData)?;
        self.sha.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn manifest(depot: &Depot, resume: &UpdateResume, scope: &Scope, bindings: Vec<Binding>) -> Result<Vec<u8>, Failure> {
    let mut payload = Payload { sha: Sha256::new(), remaining: MAX_ROW };
    serde_json::to_writer(&mut payload, resume).map_err(|_| Unavailable)?;
    let manifest = Manifest {
        scope: scope.clone(),
        payload: format!("{:x}", payload.sha.finalize()),
        store: depot.identity.clone(),
        created: resume.created_at_ms,
        from: resume.updated_from.clone(),
        to: resume.updated_to.clone(),
        bindings,
    };
    let bytes = serde_json::to_vec(&manifest).map_err(|_| Unavailable)?;
    require(bytes.len() as u64 <= MAX_MANIFEST)?;
    Ok(bytes)
}

fn check_manifest(depot: &Depot, bytes: &[u8]) -> Result<fs::Entry, Failure> {
    depot.check()?;
    let entry = depot.root.child(".handoff", false)?.open(&digest(bytes))?;
    require(entry.read(MAX_MANIFEST)? == bytes)?;
    depot.check()?;
    Ok(entry)
}

pub(crate) fn pin_handoff(store: &Store, resume: &UpdateResume, scope: &Scope) -> Result<(), String> {
    let bindings = bindings(resume).map_err(Failure::message)?;
    if bindings.is_empty() {
        return Ok(());
    }
    let depot = store.attachments()?;
    let bytes = manifest(&depot, resume, scope, bindings).map_err(Failure::message)?;
    let writer = depot.writer().map_err(Failure::message)?;
    let check = || {
        writer.verify()?;
        depot.check()
    };
    check().map_err(Failure::message)?;
    let dir = depot.root.child(".handoff", true).map_err(Failure::message)?;
    dir.publish(&digest(&bytes), &bytes, check).map_err(Failure::message)?;
    check_manifest(&depot, &bytes).map_err(Failure::message)?;
    check().map_err(Failure::message)
}

pub(crate) fn verify_handoff(store: &Store, resume: &UpdateResume, scope: &Scope) -> Result<(), String> {
    let bindings = bindings(resume).map_err(Failure::message)?;
    if bindings.is_empty() {
        return Ok(());
    }
    let depot = store.attachments()?;
    let bytes = manifest(&depot, resume, scope, bindings).map_err(Failure::message)?;
    check_manifest(&depot, &bytes).map_err(Failure::message)?;
    Ok(())
}

pub(crate) fn retire_handoff(store: &Store, claim: Claimed) -> Result<(), String> {
    if bindings(claim.parts().0).map_err(Failure::message)?.is_empty() {
        return Ok(());
    }
    store.retire_handoff(claim)
}

fn check_receipts(db: &Connection, bindings: &[Binding]) -> Result<(), Failure> {
    let mut stmt = db.prepare(
        "SELECT seq,id,CASE WHEN length(CAST(data AS BLOB))<=?3 THEN data END
         FROM messages WHERE session_id=?1 AND id=?2 AND EXISTS(SELECT 1 FROM sessions WHERE id=?1)",
    ).map_err(|_| Unavailable)?;
    for group in bindings.chunk_by(|a, b| a.sid == b.sid && a.mid == b.mid) {
        let first = &group[0];
        let mut rows = stmt.query(rusqlite::params![first.sid, first.mid, MAX_ROW as i64])
            .map_err(|_| Unavailable)?;
        let row = rows.next().map_err(|_| Unavailable)?.ok_or(Unavailable)?;
        let _: u64 = row.get(0).map_err(|_| Unavailable)?;
        require(row.get::<_, String>(1).map_err(|_| Unavailable)? == first.mid)?;
        let raw = row.get_ref(2).map_err(|_| Unavailable)?.as_str().map_err(|_| Unavailable)?;
        let m: Message = serde_json::from_str(raw).map_err(|_| Unavailable)?;
        require(m.id == first.mid && rows.next().map_err(|_| Unavailable)?.is_none())?;
        for b in group {
            require(human_images(&m).any(|(part, img)| part == b.part && *img == b.image))?;
        }
    }
    Ok(())
}

pub(crate) fn retire_checked(depot: &Depot, db: &Connection, claim: &Claimed) -> Result<(), Failure> {
    let (resume, scope) = claim.parts();
    let writer = depot.writer()?;
    let bindings = bindings(resume)?;
    require(!bindings.is_empty())?;
    // NORMAL WAL commits are not durability receipts. Do not release a pin
    // unless checkpointing completed and no other writer intervened.
    let version = || db.pragma_query_value(None, "data_version", |r| r.get::<_, i64>(0))
        .map_err(|_| Unavailable);
    let prior = version()?;
    let (busy, frames, copied): (i64, i64, i64) = db.query_row("PRAGMA wal_checkpoint(FULL)", [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(|_| Unavailable)?;
    require(busy == 0 && frames >= 0 && copied == frames)?;
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|_| Unavailable)?;
    #[cfg(test)]
    claim.at_retirement();
    require(prior == version()? && depot.matches_database(&tx))?;
    check_receipts(&tx, &bindings)?;
    let bytes = manifest(depot, resume, scope, bindings)?;
    let entry = check_manifest(depot, &bytes)?;
    let id = entry.id;
    entry.remove(|| {
        writer.verify()?;
        require(depot.matches_database(&tx) && check_manifest(depot, &bytes)?.id == id)
    })?;
    tx.commit().map_err(|_| Unavailable)
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Phase {
    BeforeLease, Start, Transaction, History, RowsEof, Handoff, DirEof, Read, ReadBlock,
    AfterHash, BeforeSeal, Seal, BeforeVerify, Verify, BeforeUnlink, Unlink, Sync, Finish,
}

#[cfg(test)]
struct Clock {
    tick: Instant,
    wall: i64,
    moves: Vec<(Phase, u64, i64)>,
    log: Vec<Phase>,
}

#[cfg(test)]
thread_local! {
    static CLOCK: std::cell::RefCell<Option<Clock>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn probe<T>(wall: i64, changes: &[(Phase, u64, i64)], run: impl FnOnce() -> T) -> (T, Vec<Phase>) {
    struct Restore(Option<Clock>);
    impl Drop for Restore {
        fn drop(&mut self) { CLOCK.replace(self.0.take()); }
    }
    let _restore = Restore(CLOCK.replace(Some(Clock {
        tick: Instant::now(), wall, moves: changes.to_vec(), log: Vec::new(),
    })));
    let result = run();
    let c = CLOCK.take().unwrap();
    assert!(c.moves.is_empty(), "clock breakpoint missed");
    (result, c.log)
}

#[cfg(test)]
pub(super) fn at_phase(phase: Phase) {
    CLOCK.with_borrow_mut(|c| {
        let Some(c) = c else { return };
        if c.log.last() == Some(&Phase::Finish) { return; }
        if phase == Phase::BeforeLease { c.log.clear(); }
        c.log.push(phase);
        if let Some(&(next, tick, wall)) = c.moves.first() && phase == next {
            c.moves.remove(0);
            c.tick += Duration::from_millis(tick);
            c.wall += wall;
        }
    });
}

#[cfg(test)]
fn clock_pair() -> (Instant, std::time::SystemTime) {
    use std::time::SystemTime;
    CLOCK.with_borrow(|c| match c {
        Some(c) => (c.tick, SystemTime::UNIX_EPOCH + Duration::from_millis(c.wall.max(0) as u64)),
        None => (Instant::now(), SystemTime::now()),
    })
}

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_AFTER_MARK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static EXPIRE_AT_HASH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct Budget {
    deadline: Instant,
    wall: std::time::SystemTime,
    rows: usize,
    files: usize,
}

impl Budget {
    fn check(&self) -> Result<(), Failure> {
        #[cfg(test)]
        let (tick, wall) = clock_pair();
        #[cfg(not(test))]
        let (tick, wall) = (Instant::now(), std::time::SystemTime::now());
        require(
            self.rows <= MAX_RECORDS && self.files <= MAX_RECORDS && tick < self.deadline && wall >= self.wall,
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
    budget.check()?;
    for (query, stash) in [
        ("SELECT CASE WHEN length(CAST(data AS BLOB)) <= ?1 THEN data END FROM messages", false),
        ("SELECT CASE WHEN length(CAST(stashed_resume AS BLOB)) <= ?1 THEN stashed_resume END FROM sessions WHERE stashed_resume IS NOT NULL", true),
    ] {
        #[cfg(test)]
        at_phase(Phase::History);
        let mut stmt = db.prepare(query).map_err(|_| Unavailable)?;
        let mut rows = stmt.query([MAX_ROW as i64]).map_err(|_| Unavailable)?;
        while let Some(row) = rows.next().map_err(|_| Unavailable)? {
            budget.rows += 1;
            budget.check()?;
            let raw = row.get_ref(0).map_err(|_| Unavailable)?.as_str().map_err(|_| Unavailable)?;
            require(raw.len() <= MAX_ROW)?;
            budget.check()?;
            if stash {
                let resume: StashedResume = serde_json::from_str(raw).map_err(|_| Unavailable)?;
                for m in &resume.pending_queue {
                    budget.rows += 1;
                    budget.check()?;
                    collect(m, &mut keep)?;
                }
            } else {
                let m: Message = serde_json::from_str(raw).map_err(|_| Unavailable)?;
                collect(&m, &mut keep)?;
            }
            budget.check()?;
        }
        #[cfg(test)]
        at_phase(Phase::RowsEof);
    }
    #[cfg(test)]
    at_phase(Phase::Handoff);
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
        budget.check()?;
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| Unavailable)?;
        require(manifest.store == depot.identity && !manifest.bindings.is_empty())?;
        require(manifest.scope.valid() && hex(&manifest.payload, 64) && manifest.created > 0)?;
        require(manifest.bindings.windows(2).all(|pair| {
            let [a, b] = [&pair[0], &pair[1]];
            (&a.sid, &a.mid, a.part) < (&b.sid, &b.mid, b.part)
        }))?;
        for b in manifest.bindings {
            budget.rows += 1;
            budget.check()?;
            require(crate::store::valid_id(&b.sid) && crate::store::valid_id(&b.mid))?;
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
    nonce: String,
}

pub(super) fn forget(
    depot: &Depot,
    name: &str,
    check: impl Fn() -> Result<(), Failure>,
) -> Result<(), Failure> {
    // A new send can reuse an object even if it is unreferenced again by
    // next startup. Cancel its old candidate before accepting the new ref.
    match depot.root.child(".gc", false).and_then(|d| d.open(name)) {
        Err(Missing) => match depot.root.child(".gc", false) {
            Ok(gc) => gc.sync(),
            Err(Missing) => Ok(()),
            Err(e) => Err(e),
        },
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

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Seal {
    version: u8,
    store: String,
    lease: fs::Id,
    root: fs::Id,
    marker: fs::Id,
    round: String,
    at: i64,
    marks: Vec<String>,
    next_scratch: bool,
    // Last object digest (64) followed by last scratch shard + nonce (36).
    cursor: Option<String>,
}

const COMPLETE: &str = "complete";
const CURSOR_LEN: usize = 64 + 4 + 32;
const HEADER: usize = 8 + 32;

fn checksum(body: &[u8]) -> [u8; 32] {
    Sha256::new().chain_update(b"ref/attachments/gc/v1\0")
        .chain_update((body.len() as u64).to_le_bytes()).chain_update(body).finalize().into()
}

impl Seal {
    fn encode(&self) -> Result<Vec<u8>, Failure> {
        let body = serde_json::to_vec(self).map_err(|_| Unavailable)?;
        require(body.len() + HEADER <= MAX_MANIFEST as usize)?;
        let mut encoded = (body.len() as u64).to_le_bytes().to_vec();
        encoded.extend(checksum(&body));
        encoded.extend(body);
        Ok(encoded)
    }

    fn contains(&self, hash: &str) -> bool {
        self.marks.binary_search_by(|v| v.as_str().cmp(hash)).is_ok()
    }
}

fn read_seal(gc: &Arc<fs::Dir>, depot: &Depot, now: i64) -> Result<Option<Seal>, Failure> {
    let file = match gc.open(COMPLETE) {
        Err(Missing) => return Ok(None),
        result => result?,
    };
    let bytes = file.read(MAX_MANIFEST)?;
    require(bytes.len() > HEADER)?;
    let body = &bytes[HEADER..];
    require(bytes[..8] == (body.len() as u64).to_le_bytes() && bytes[8..HEADER] == checksum(body))?;
    let seal: Seal = serde_json::from_slice(body).map_err(|_| Damaged)?;
    require(seal.version == 1 && seal.store == depot.identity && hex(&seal.round, 32))?;
    require(seal.lease == depot.lease.entry.id && seal.root == depot.root.id() && seal.marker == depot.marker)?;
    require((1..=now).contains(&seal.at) && seal.cursor.as_ref().is_none_or(|v| hex(v, CURSOR_LEN)))?;
    require(seal.marks.len() <= MAX_RECORDS && seal.marks.iter().all(|s| hex(s, 64)))?;
    require(seal.marks.windows(2).all(|w| w[0] < w[1]))?;
    gc.sync()?;
    Ok(Some(seal))
}

impl Candidate {
    fn read(gc: &Arc<fs::Dir>, name: &str, depot: &Depot) -> Result<(Self, String), Failure> {
        let bytes = gc.open(name)?.read(1024)?;
        let mark: Self = serde_json::from_slice(&bytes).map_err(|_| Damaged)?;
        require(mark.store == depot.identity && mark.hex == name && hex(&mark.nonce, 32))?;
        Ok((mark, digest(&bytes)))
    }

    fn certified(&self, item: &Object, hash: &str, previous: &Seal) -> bool {
        self.file == item.file && self.lease == previous.lease && self.root == previous.root
            && self.marker == previous.marker && (1..=previous.at).contains(&self.since)
            && previous.contains(hash)
    }
}

enum SweepOutcome {
    Complete,
    Deferred,
    Removed,
    RemovalUnknown,
}

enum Target {
    Object(Object),
    Scratch(String, String, String, fs::Id),
}

struct Scan {
    previous: Option<Seal>,
    forget: Vec<String>,
    add: Vec<Candidate>,
    seal: Seal,
    target: Option<Target>,
    roots: HashSet<String>,
    gc: Option<fs::Id>,
    complete: Option<fs::Id>,
    retained: Vec<(String, String)>,
}

fn select_target(seal: &mut Seal, objects: BTreeMap<String, Object>,
    scratch: Vec<(String, String, String, fs::Id)>) -> Option<Target> {
    let mut cursor = seal.cursor.take().unwrap_or_else(|| "0".repeat(CURSOR_LEN));
    let chosen = if !scratch.is_empty() && (objects.is_empty() || seal.next_scratch) {
        let (a, b, name, id) = scratch.into_iter().min_by_key(|(a, b, name, _)| {
            let key = format!("{a}{b}{}", &name[5..]);
            (key.as_str() <= &cursor[64..], key)
        })?;
        cursor.replace_range(64.., &format!("{a}{b}{}", &name[5..]));
        seal.next_scratch = false;
        Some(Target::Scratch(a, b, name, id))
    } else if let Some((key, item)) = objects.into_iter().min_by_key(|(key, _)| {
        (key.as_str() <= &cursor[..64], key.clone())
    }) {
        cursor.replace_range(..64, &key);
        seal.next_scratch = true;
        Some(Target::Object(item))
    } else {
        None
    };
    seal.cursor = Some(cursor);
    chosen
}

fn plan(depot: &Depot, db: &Connection, now: i64, budget: &mut Budget) -> Result<Scan, Failure> {
    budget.check()?;
    require(now > 0 && depot.lease.exclusive && depot.matches_database(db))?;
    depot.check()?;
    let items = inventory(depot, budget)?;
    let roots = roots(depot, db, budget)?;
    let mut marks = BTreeMap::new();
    let mut gc_id = None;
    let mut complete = None;
    let previous = match depot.root.child(".gc", false) {
        Ok(gc) => {
            gc_id = Some(gc.id());
            let previous = read_seal(&gc, depot, now)?;
            for e in gc.entries()? {
                let name = budget.name(e)?;
                if name == COMPLETE {
                    complete = Some(gc.open(COMPLETE)?.id);
                } else if name.strip_prefix(".tmp-").is_some_and(|s| hex(s, 32)) {
                    gc.scratch(&name)?.verify()?;
                } else {
                    require(hex(&name, 64))?;
                    let mark = Candidate::read(&gc, &name, depot)?;
                    require(marks.insert(name, mark).is_none())?;
                }
            }
            require(previous.is_some() == complete.is_some())?;
            previous
        }
        Err(Missing) => None,
        Err(e) => return Err(e),
    };
    let mut seal = Seal {
        version: 1, store: depot.identity.clone(), lease: depot.lease.entry.id,
        root: depot.root.id(), marker: depot.marker, round: crate::util::random_hex(32),
        at: now, marks: Vec::new(), next_scratch: previous.as_ref().is_some_and(|s| s.next_scratch),
        cursor: previous.as_ref().and_then(|s| s.cursor.clone()),
    };
    let mut mature = BTreeMap::new();
    let mut add = Vec::new();
    let mut retained = Vec::new();
    for item in items.objects {
        budget.check()?;
        let name = &item.key.hex;
        if roots.contains(name) {
            continue;
        }
        item.checked(depot)?;
        #[cfg(test)]
        at_phase(Phase::AfterHash);
        #[cfg(test)]
        EXPIRE_AT_HASH.with(|n| {
            if n.get() == 1 {
                budget.deadline = Instant::now();
            }
            n.set(n.get().saturating_sub(1));
        });
        budget.check()?;
        if let Some((mark, hash)) = marks.get(name).filter(|(mark, hash)| {
            previous.as_ref().is_some_and(|s| mark.certified(&item, hash, s))
        }) {
            let eligible = now.checked_sub(mark.since).is_some_and(|age| age >= GRACE);
            retained.push((name.clone(), hash.clone()));
            seal.marks.push(hash.clone());
            marks.remove(name);
            if eligible {
                mature.insert(name.clone(), item);
            }
        } else {
            let mark = Candidate {
                store: depot.identity.clone(), hex: name.clone(), lease: seal.lease,
                root: seal.root, marker: seal.marker, file: item.file, since: now,
                nonce: crate::util::random_hex(32),
            };
            seal.marks.push(digest(&serde_json::to_vec(&mark).map_err(|_| Unavailable)?));
            add.push(mark);
        }
    }
    seal.marks.sort_unstable();
    require(seal.marks.windows(2).all(|w| w[0] < w[1]))?;
    let target = select_target(&mut seal, mature, items.scratch);
    budget.check()?;
    Ok(Scan { previous, forget: marks.into_keys().collect(), add, seal, target,
        roots, gc: gc_id, complete, retained })
}

fn guard(depot: &Depot, db: &Connection, budget: &Budget) -> Result<(), Failure> {
    budget.check()?;
    require(depot.lease.exclusive && depot.matches_database(db))?;
    depot.check()?;
    budget.check()
}

fn seal(depot: &Depot, tx: &Transaction<'_>, scan: &Scan, budget: &mut Budget) -> Result<(), Failure> {
    let check = || guard(depot, tx, budget);
    let bytes = scan.seal.encode()?;
    check()?;
    let gc = depot.root.child(".gc", scan.gc.is_none())?;
    require(scan.gc.is_none_or(|id| id == gc.id()))?;
    for name in &scan.forget {
        check()?;
        forget(depot, name, check)?;
    }
    for mark in &scan.add {
        check()?;
        let raw = serde_json::to_vec(mark).map_err(|_| Unavailable)?;
        gc.publish(&mark.hex, &raw, check)?;
        #[cfg(test)]
        require(!FAIL_AFTER_MARK.replace(false))?;
        check()?;
        require(gc.open(&mark.hex)?.read(1024)? == raw)?;
    }
    for (name, hash) in &scan.retained {
        check()?;
        require(Candidate::read(&gc, name, depot)?.1 == *hash)?;
    }
    check()?;
    require(read_seal(&gc, depot, scan.seal.at)? == scan.previous)?;
    if let Some(id) = scan.complete {
        let old = gc.open(COMPLETE)?;
        require(old.id == id)?;
        old.remove(check)?;
    }
    check()?;
    // No authority during this gap. A torn round can only lose observations.
    #[cfg(test)]
    at_phase(Phase::BeforeSeal);
    gc.publish(COMPLETE, &bytes, check)?;
    check()?;
    require(read_seal(&gc, depot, scan.seal.at)?.as_ref() == Some(&scan.seal))
}

fn apply_one(depot: &Depot, db: &Connection, scan: &Scan, budget: &mut Budget) -> SweepOutcome {
    let Some(target) = &scan.target else { return SweepOutcome::Complete };
    let checked = (|| {
        guard(depot, db, budget)?;
        // Recheck against the same row/file limits, not half those limits.
        budget.rows = 0;
        budget.files = 0;
        require(roots(depot, db, budget)? == scan.roots)?;
        let gc = depot.root.child(".gc", false)?;
        require(read_seal(&gc, depot, scan.seal.at)?.as_ref() == Some(&scan.seal))?;
        budget.check()?;
        match target {
            Target::Object(item) => {
                let (mark, hash) = Candidate::read(&gc, &item.key.hex, depot)?;
                require(scan.previous.as_ref().is_some_and(|s| mark.certified(item, &hash, s)))?;
                require(scan.seal.contains(&hash) && scan.seal.at - mark.since >= GRACE)?;
                budget.check()?;
                item.checked(depot)
            }
            Target::Scratch(a, b, name, id) => {
                let file = fs::shard(&depot.root, a, b, false)?.scratch(name)?;
                require(file.id == *id)?;
                Ok(file)
            }
        }
    })();
    let Ok(file) = checked else { return SweepOutcome::Deferred };
    let attempted = std::cell::Cell::new(false);
    #[cfg(test)]
    at_phase(Phase::BeforeVerify);
    if file.remove(|| {
        #[cfg(test)]
        at_phase(Phase::BeforeUnlink);
        guard(depot, db, budget)?;
        attempted.set(true);
        Ok(())
    }).is_ok() {
        SweepOutcome::Removed
    } else if attempted.get() {
        SweepOutcome::RemovalUnknown
    } else {
        SweepOutcome::Deferred
    }
}

fn sweep(depot: &Depot, db: &Connection, now: i64) -> Result<SweepOutcome, Failure> {
    require(depot.root.supports_sweep())?;
    #[cfg(test)]
    let (tick, wall) = clock_pair();
    #[cfg(not(test))]
    let (tick, wall) = (Instant::now(), std::time::SystemTime::now());
    let mut budget = Budget {
        deadline: tick + Duration::from_secs(2), rows: 0, files: 0, wall,
    };
    #[cfg(test)]
    { at_phase(Phase::Start); at_phase(Phase::Transaction); }
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|_| Unavailable)?;
    let scan = plan(depot, &tx, now, &mut budget)?;
    if scan.gc.is_none() && scan.seal.marks.is_empty() && scan.target.is_none() {
        tx.commit().map_err(|_| Unavailable)?;
        return Ok(SweepOutcome::Complete);
    }
    seal(depot, &tx, &scan, &mut budget)?;
    let outcome = apply_one(depot, &tx, &scan, &mut budget);
    if tx.commit().is_err() {
        return Ok(SweepOutcome::RemovalUnknown);
    }
    Ok(outcome)
}
