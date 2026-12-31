use super::*;
use crate::update::resume::{Claimed, Scope, UpdateResume};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde::Serialize;
use std::collections::HashSet;
use std::time::{Duration, Instant};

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
        Ok(Arc::new(Self {
            entry,
            data: data.clone(),
            exclusive,
        }))
    }

    fn locked_root(&self, create: bool) -> Result<Arc<fs::Dir>, Failure> {
        let root = fs::open_root(&self.data, create)?;
        #[cfg(unix)]
        root.lock_root(self.exclusive)?;
        Ok(root)
    }

    pub(super) fn verify(&self) -> Result<(), Failure> {
        self.data.verify()?;
        self.entry.verify()
    }
}

pub(crate) enum Opened {
    Shared {
        lease: Arc<Lease>,
        depot: Option<Arc<Depot>>,
    },
    TextOnly,
}

impl Opened {
    pub(crate) fn shared(&self) -> bool {
        matches!(self, Self::Shared { .. })
    }

    pub(crate) fn checkout(&self, db: &Connection) -> Option<&Arc<Depot>> {
        match self {
            Self::Shared {
                lease,
                depot: Some(d),
            } if Arc::ptr_eq(lease, &d.lease) && d.matches_database(db) && d.check().is_ok() => {
                Some(d)
            }
            _ => None,
        }
    }
}

fn attach(db: &Connection, lease: Arc<Lease>, root: Arc<fs::Dir>) -> Result<Depot, Failure> {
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

fn initialize(lease: &Lease, db: &Connection) -> Result<Arc<fs::Dir>, Failure> {
    require(lease.exclusive)?;
    let root = lease.locked_root(true)?;
    let tx =
        Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|_| Unavailable)?;
    let (id, bound) = identity(&tx)?;
    lease.verify()?;
    if !bound {
        // The only resumable interruption is a matching marker with
        // no other state. A bound database never reaches the create path.
        let mut marked = false;
        for e in root.entries()? {
            require(e? == ".store-id")?;
            marked = true;
        }
        if !marked {
            use std::io::Write;
            root.guarded_stage(
                ".store-id",
                |f| f.write_all(id.as_bytes()),
                |allowed| {
                    lease.verify()?;
                    let (current, bound) = identity(&tx)?;
                    require(!bound && current == id)?;
                    let mut entries = root.entries()?;
                    require(entries.next().transpose()?.as_deref() == allowed)?;
                    require(entries.next().is_none())
                },
            )?;
        }
        let marker = root.open(".store-id")?;
        require(marker.read(32)? == id.as_bytes())?;
        if marked {
            marker.resync()?;
        }
        lease.data.sync()?;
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
    tx.commit().map_err(|_| Unavailable)?;
    // Keep the locked handle through attach. A concurrent fork can keep the
    // old flock alive until exec, blocking a new lock on our own root.
    Ok(root)
}

pub(crate) fn open(data_dir: &Path, db: &Connection) -> Result<Opened, Failure> {
    let Ok(data) = fs::data_dir(data_dir) else {
        return Ok(Opened::TextOnly);
    };
    let data_id = data.id();
    let mut expected = None;
    let mut disabled = false;
    if let Ok(lease) = Lease::acquire(&data, true) {
        let root = if matches!(identity(db), Ok((_, false))) {
            let previous: i64 = db
                .pragma_query_value(None, "synchronous", |r| r.get(0))
                .map_err(|_| Unavailable)?;
            db.pragma_update(None, "synchronous", "FULL")
                .map_err(|_| Unavailable)?;
            let initialized = initialize(&lease, db);
            db.pragma_update(None, "synchronous", previous)
                .map_err(|_| Unavailable)?;
            initialized
        } else {
            lease.locked_root(false)
        };
        if let Ok(depot) = root.and_then(|root| attach(db, lease, root)) {
            expected = Some(depot.binding());
        } else {
            disabled = true;
        }
    }
    // Never downgrade an open file description or lend references in this gap.
    drop(data);
    let until = Instant::now() + Duration::from_secs(3);
    let lease = loop {
        let Ok(data) = fs::data_dir(data_dir) else {
            return Ok(Opened::TextOnly);
        };
        if data.id() != data_id {
            return Ok(Opened::TextOnly);
        }
        match Lease::acquire(&data, false) {
            Ok(lease) => break lease,
            Err(Busy) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return Ok(Opened::TextOnly),
        }
    };
    let depot = if disabled {
        None
    } else {
        lease
            .locked_root(false)
            .and_then(|root| attach(db, lease.clone(), root))
            .ok()
            .filter(|d| expected.is_none_or(|binding| binding == d.binding()))
            .map(Arc::new)
    };
    Ok(Opened::Shared { lease, depot })
}

impl Depot {
    fn binding(&self) -> (fs::Id, fs::Id, fs::Id, String) {
        (
            self.lease.entry.id,
            self.root.id(),
            self.marker,
            self.identity.clone(),
        )
    }
}

#[derive(Serialize)]
struct Binding {
    sid: String,
    mid: String,
    part: usize,
    image: ImageData,
}

#[derive(Serialize)]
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
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or(std::io::ErrorKind::InvalidData)?;
        self.sha.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn manifest(
    depot: &Depot,
    resume: &UpdateResume,
    scope: &Scope,
    bindings: Vec<Binding>,
) -> Result<Vec<u8>, Failure> {
    let mut payload = Payload {
        sha: Sha256::new(),
        remaining: MAX_ROW,
    };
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

pub(crate) fn pin_handoff(
    store: &Store,
    resume: &UpdateResume,
    scope: &Scope,
) -> Result<(), String> {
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
    let dir = depot
        .root
        .child(".handoff", true)
        .map_err(Failure::message)?;
    dir.publish(&digest(&bytes), &bytes, check)
        .map_err(Failure::message)?;
    check_manifest(&depot, &bytes).map_err(Failure::message)?;
    check().map_err(Failure::message)
}

pub(crate) fn verify_handoff(
    store: &Store,
    resume: &UpdateResume,
    scope: &Scope,
) -> Result<(), String> {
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
    if bindings(claim.parts().0)
        .map_err(Failure::message)?
        .is_empty()
    {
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
        let mut rows = stmt
            .query(rusqlite::params![first.sid, first.mid, MAX_ROW as i64])
            .map_err(|_| Unavailable)?;
        let row = rows.next().map_err(|_| Unavailable)?.ok_or(Unavailable)?;
        let _: u64 = row.get(0).map_err(|_| Unavailable)?;
        require(row.get::<_, String>(1).map_err(|_| Unavailable)? == first.mid)?;
        let raw = row
            .get_ref(2)
            .map_err(|_| Unavailable)?
            .as_str()
            .map_err(|_| Unavailable)?;
        let m: Message = serde_json::from_str(raw).map_err(|_| Unavailable)?;
        require(m.id == first.mid && rows.next().map_err(|_| Unavailable)?.is_none())?;
        for b in group {
            require(human_images(&m).any(|(part, img)| part == b.part && *img == b.image))?;
        }
    }
    Ok(())
}

pub(crate) fn retire_checked(
    depot: &Depot,
    db: &Connection,
    claim: &Claimed,
) -> Result<(), Failure> {
    let (resume, scope) = claim.parts();
    let writer = depot.writer()?;
    let bindings = bindings(resume)?;
    require(!bindings.is_empty())?;
    // NORMAL WAL commits are not durability receipts. Do not release a pin
    // unless checkpointing completed and no other writer intervened.
    let version = || {
        db.pragma_query_value(None, "data_version", |r| r.get::<_, i64>(0))
            .map_err(|_| Unavailable)
    };
    let prior = version()?;
    let (busy, frames, copied): (i64, i64, i64) = db
        .query_row("PRAGMA wal_checkpoint(FULL)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|_| Unavailable)?;
    require(busy == 0 && frames >= 0 && copied == frames)?;
    let tx =
        Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|_| Unavailable)?;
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

#[cfg(all(test, unix))]
#[test]
fn bootstrap_keeps_the_locked_root_through_attach() {
    let dir = super::tests::fixture_temp().join(crate::util::random_hex(32));
    std::fs::create_dir(&dir).unwrap();
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE attachment_store(singleton INTEGER, id TEXT, bound INTEGER);
         INSERT INTO attachment_store VALUES(1, '0123456789abcdef0123456789abcdef', 0);",
    )
    .unwrap();
    let data = fs::data_dir(&dir).unwrap();
    let lease = Lease::acquire(&data, true).unwrap();
    let root = initialize(&lease, &db).unwrap();

    // Model an inherited descriptor still holding the original flock.
    let held = root.clone();
    assert!(matches!(lease.locked_root(false), Err(Busy)));
    let depot = attach(&db, lease, root).unwrap();
    assert!(Arc::ptr_eq(&depot.root, &held));
    drop((held, depot, data));

    let opened = open(&dir, &db).unwrap();
    assert!(opened.checkout(&db).is_some());
    drop(opened);
    std::fs::remove_dir_all(dir).unwrap();
}
