use super::*;
use crate::util::create_dir_all_private;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::fs::File;
use std::io::{ErrorKind, Read};

const MARKER_FILE: &str = ".store-id";
const MARKER_LEN: u64 = 32;

fn identity(db: &Connection) -> Result<(String, bool), Failure> {
    let (id, bound): (String, i64) = db
        .query_row(
            "SELECT id, bound FROM attachment_store
             WHERE singleton=1 AND (SELECT count(*) FROM attachment_store)=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| {
            tracing::warn!(error = %e, "failed to query attachment_store identity");
            Unavailable
        })?;
    if !hex(&id, 32) || !matches!(bound, 0 | 1) {
        tracing::warn!("invalid attachment_store identity row");
        return Err(Unavailable);
    }
    Ok((id, bound == 1))
}

fn read_marker(path: &Path) -> Result<Vec<u8>, Failure> {
    let file = File::open(path).map_err(|e| {
        tracing::warn!(
            path = %path.display(),
            error = %e,
            "failed to open attachment store marker"
        );
        Unavailable
    })?;
    let mut bytes = Vec::new();
    file.take(MARKER_LEN + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "failed to read attachment store marker"
            );
            Unavailable
        })?;
    Ok(bytes)
}

pub(crate) fn open(data_dir: &Path, db: &Connection) -> Result<Arc<Depot>, Failure> {
    let root = data_dir.join("attachments");
    let marker = root.join(MARKER_FILE);
    let (id, bound) = identity(db)?;

    if bound {
        let actual = read_marker(&marker)?;
        if actual != id.as_bytes() {
            tracing::warn!(
                root = %root.display(),
                marker = %marker.display(),
                "attachment store marker does not match database identity"
            );
            return Err(Unavailable);
        }
        return Ok(Arc::new(Depot { root, identity: id }));
    }

    if let Err(e) = create_dir_all_private(&root) {
        tracing::warn!(
            root = %root.display(),
            error = %e,
            "failed to create attachment store directory"
        );
        return Err(Unavailable);
    }
    match publish_new(&marker, id.as_bytes()) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let actual = read_marker(&marker)?;
            if actual != id.as_bytes() {
                tracing::warn!(
                    root = %root.display(),
                    marker = %marker.display(),
                    "refusing to take over mismatched attachment store marker"
                );
                return Err(Unavailable);
            }
        }
        Err(e) => {
            tracing::warn!(
                root = %root.display(),
                marker = %marker.display(),
                error = %e,
                "failed to write attachment store marker"
            );
            return Err(Unavailable);
        }
    }

    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate).map_err(|e| {
        tracing::warn!(
            root = %root.display(),
            error = %e,
            "failed to begin attachment store binding transaction"
        );
        Unavailable
    })?;
    let (current, now_bound) = identity(&tx)?;
    if current != id {
        tracing::warn!(
            root = %root.display(),
            "attachment store identity changed during binding"
        );
        return Err(Unavailable);
    }
    if !now_bound {
        let changed = tx
            .execute(
                "UPDATE attachment_store SET bound=1 WHERE singleton=1 AND id=? AND bound=0",
                [&id],
            )
            .map_err(|e| {
                tracing::warn!(
                    root = %root.display(),
                    error = %e,
                    "failed to mark attachment store bound"
                );
                Unavailable
            })?;
        if changed != 1 {
            tracing::warn!(
                root = %root.display(),
                changed,
                "unexpected row count when marking attachment store bound"
            );
            return Err(Unavailable);
        }
    }
    tx.commit().map_err(|e| {
        tracing::warn!(
            root = %root.display(),
            error = %e,
            "failed to commit attachment store binding"
        );
        Unavailable
    })?;

    Ok(Arc::new(Depot { root, identity: id }))
}
