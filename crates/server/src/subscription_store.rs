//! Local subscription storage. Callers hold `config_files_lock` and run
//! synchronous I/O on a blocking worker. No network requests, config expansion,
//! or editor drafts belong in this module.

use crate::api::ApiError;
use crate::config_files::{ResolvedProfile, resolve_profile};
use crate::subscription_patch::{self as patch, Patch};
use crate::subscriptions::{SUBSCRIPTIONS_STATE_FILE, SubscriptionState};
use crate::util::write_atomic;
use ref_config::{PROFILES_FILE, ProfileManifest, SubscriptionSpec};
use ref_proto::{ERR_CONFIG_COMMIT_UNKNOWN, ERR_CONFIG_STALE, ERR_CONFIG_UNAVAILABLE, EditStatus};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const MIB: usize = 1 << 20;
const MAX_MANIFEST: usize = MIB;
const MAX_ITEM: usize = 16 * MIB;
const MAX_STATES: usize = 32 * MIB;
const MAX_LOCAL: usize = 8 * MIB;
const VERSION: u32 = 1;

type Result<T> = std::result::Result<T, ApiError>;

fn unavailable() -> ApiError {
    ApiError::coded(
        ERR_CONFIG_UNAVAILABLE,
        "Config storage is unavailable.",
    )
}

fn stale() -> ApiError {
    ApiError::coded(
        ERR_CONFIG_STALE,
        "Config changed. Read it again before saving.",
    )
}

fn unknown() -> ApiError {
    ApiError::coded(
        ERR_CONFIG_COMMIT_UNKNOWN,
        "Config write partially applied. Read again before retrying.",
    )
}

fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(unavailable()) }
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn token() -> String {
    format!("{:032x}", rand::random::<u128>())
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Candidate {
    pub(crate) raw: String,
    pub(crate) sha256: String,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) schema: u32,
    pub(crate) binding: String,
    pub(crate) source_sha256: String,
    pub(crate) revision: String,
    pub(crate) base: String,
    pub(crate) patch: Patch,
    pub(crate) candidate: Option<Candidate>,
    pub(crate) effective_sha256: String,
    pub(crate) blocked: Vec<String>,
    pub(crate) trust_required: bool,
    // Legacy rc.12 field kept readable on deserialization; no longer recomputed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    seal: String,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Record(<private>)")
    }
}

impl Record {
    pub(crate) fn new(url: &str, base: String) -> Self {
        Self {
            schema: VERSION,
            binding: token(),
            source_sha256: sha256(url.as_bytes()),
            revision: token(),
            effective_sha256: sha256(base.as_bytes()),
            base,
            patch: Patch::default(),
            candidate: None,
            blocked: Vec::new(),
            trust_required: false,
            seal: String::new(),
        }
    }

    pub(crate) fn renew(&mut self) {
        self.revision = token();
        for op in &mut self.patch.0 {
            op.id.get_or_insert_with(token);
        }
    }
}

pub(crate) struct CommitPlan {
    pub(crate) manifest: ProfileManifest,
    pub(crate) state: Option<SubscriptionState>,
    pub(crate) effective: Option<Vec<u8>>,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) file: String,
    pub(crate) revision: String,
    pub(crate) target: ResolvedProfile,
    pub(crate) manifest: ProfileManifest,
    pub(crate) spec: Option<SubscriptionSpec>,
    pub(crate) state: Option<SubscriptionState>,
    pub(crate) effective: Option<Vec<u8>>,
    pub(crate) status: Option<EditStatus>,
    home: Option<PathBuf>,
}

impl Snapshot {
    pub(crate) fn record(&self) -> Option<&Record> {
        self.state.as_ref()?.record.as_ref()
    }

    // Other profiles may change during an HTTP request; only compare this target.
    pub(crate) fn same_target(&self, other: &Self) -> bool {
        self.target == other.target
            && self.spec == other.spec
            && self.revision == other.revision
            && self.effective == other.effective
            && self.state == other.state
    }
}

type Table = BTreeMap<String, Box<RawValue>>;

/// Pre-loaded manifest and subscription state table for single-pass listing.
pub(crate) struct StoreTables {
    pub(crate) manifest: ProfileManifest,
    specs: Vec<(ResolvedProfile, Option<PathBuf>, SubscriptionSpec)>,
    /// `None` only when `subscriptions-state.json` existed and could not be read or parsed.
    states: Option<Table>,
}

impl StoreTables {
    fn find_spec(&self, target: &ResolvedProfile) -> Result<Option<SubscriptionSpec>> {
        let target_real = dunce::canonicalize(&target.path).ok();
        let mut found = None;
        for (other, other_real, spec) in &self.specs {
            let same = other.state_key == target.state_key
                || other.path == target.path
                || (target_real.is_some() && *other_real == target_real);
            if !same {
                continue;
            }
            require(found.is_none() && other.state_key == target.state_key)?;
            found = Some(spec.clone());
        }
        Ok(found)
    }
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| unavailable())
}

fn read_bytes(path: &Path, max: usize) -> Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            tracing::warn!(
                "config read failed for {}: kind={:?} os={:?}",
                path.display(),
                e.kind(),
                e.raw_os_error()
            );
            return Err(unavailable());
        }
    };
    let mut bytes = Vec::new();
    let limit = (max as u64).saturating_add(1);
    if let Err(e) = file.take(limit).read_to_end(&mut bytes) {
        tracing::warn!(
            "config read failed for {}: kind={:?} os={:?}",
            path.display(),
            e.kind(),
            e.raw_os_error()
        );
        return Err(unavailable());
    }
    if bytes.len() > max {
        tracing::warn!(
            "config file {} exceeds size limit ({} bytes)",
            path.display(),
            max
        );
        return Err(unavailable());
    }
    Ok(Some(bytes))
}

fn read_manifest(dir: &Path) -> Result<ProfileManifest> {
    let path = dir.join(PROFILES_FILE);
    let Some(bytes) = read_bytes(&path, MAX_MANIFEST)? else {
        return Ok(ProfileManifest::default());
    };
    let raw = std::str::from_utf8(&bytes).map_err(|_| {
        tracing::warn!("profiles manifest {} is not valid UTF-8", path.display());
        unavailable()
    })?;
    let m = ref_config::parse_profiles_manifest(raw).map_err(|e| {
        tracing::warn!(
            "failed to parse profiles manifest {}: {e}",
            path.display()
        );
        unavailable()
    })?;
    require(m.subscriptions.len() <= 1024)?;
    Ok(m)
}

// Never treat a damaged table as empty. Keep unrecognized entries intact
// when committing a different, valid entry. Duplicate keys are ambiguous.
fn parse_table(bytes: &[u8], path: &Path) -> Result<Table> {
    use serde::Deserializer;
    use serde::de::{Error, MapAccess, Visitor};
    struct Rows;
    impl<'de> Visitor<'de> for Rows {
        type Value = Table;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("subscription states")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Table, A::Error> {
            let mut states = Table::new();
            while let Some(key) = map.next_key::<String>()? {
                if states.len() >= 4096 || states.contains_key(&key) {
                    return Err(A::Error::custom("invalid state table"));
                }
                states.insert(key, map.next_value()?);
            }
            Ok(states)
        }
    }
    let mut reader = serde_json::Deserializer::from_slice(bytes);
    let rows = reader.deserialize_map(Rows).map_err(|e| {
        tracing::warn!(
            "failed to parse subscription states {}: {:?} at line {} col {}",
            path.display(),
            e.classify(),
            e.line(),
            e.column()
        );
        unavailable()
    })?;
    reader.end().map_err(|e| {
        tracing::warn!(
            "trailing data in subscription states {}: {:?} at line {} col {}",
            path.display(),
            e.classify(),
            e.line(),
            e.column()
        );
        unavailable()
    })?;
    Ok(rows)
}

fn read_state_table(dir: &Path) -> Result<Table> {
    let path = dir.join(SUBSCRIPTIONS_STATE_FILE);
    let Some(bytes) = read_bytes(&path, MAX_STATES)? else {
        return Ok(Table::new());
    };
    parse_table(&bytes, &path)
}

fn legacy(row: &RawValue) -> bool {
    // A pre-v8 (rc.11) row may contain only the old fields.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Legacy {
        #[serde(rename = "last_checked_at")]
        _checked: Option<i64>,
        #[serde(rename = "last_updated_at")]
        _updated: Option<i64>,
        #[serde(rename = "etag")]
        _etag: Option<String>,
        #[serde(rename = "last_modified")]
        _modified: Option<String>,
        #[serde(rename = "last_error")]
        _error: Option<String>,
        #[serde(rename = "content_sha256")]
        _digest: Option<String>,
    }
    row.get().len() <= MAX_ITEM && serde_json::from_str::<Legacy>(row.get()).is_ok()
}

fn decode(row: &RawValue) -> Option<SubscriptionState> {
    if row.get().len() > MAX_ITEM {
        return None;
    }
    let state: SubscriptionState = serde_json::from_str(row.get()).ok()?;
    match state.schema {
        0 if legacy(row) => Some(state),
        VERSION if state.record.as_ref()?.schema == VERSION => Some(state),
        _ => None,
    }
}

pub(crate) fn read_states(dir: &Path) -> Result<BTreeMap<String, SubscriptionState>> {
    Ok(read_state_table(dir)?
        .into_iter()
        .filter_map(|(k, v)| decode(&v).map(|s| (k, s)))
        .collect())
}

fn validate_record(record: &Record, state: &SubscriptionState, spec: &SubscriptionSpec) -> Result<()> {
    require(record.schema == VERSION && state.schema == VERSION)?;
    require(!record.binding.is_empty() && !record.revision.is_empty())?;
    require(record.source_sha256 == sha256(spec.url.as_bytes()))?;
    require(record.base.len() <= 2 * MIB && record.patch.0.len() <= 4096)?;
    let mut ids = HashSet::with_capacity(record.patch.0.len());
    for op in &record.patch.0 {
        let id = op.id.as_deref().ok_or_else(unavailable)?;
        require(!id.is_empty() && id.len() <= 128 && ids.insert(id))?;
    }
    if let Some(c) = &record.candidate {
        require(c.raw.len() <= 2 * MIB && c.sha256 == sha256(c.raw.as_bytes()))?;
        for id in &record.blocked {
            require(ids.remove(id.as_str()))?;
        }
    } else {
        require(record.blocked.is_empty() && !record.trust_required)?;
    }
    Ok(())
}

fn inspect(
    eff_sha: Option<&str>,
    spec: &SubscriptionSpec,
    state: Option<&SubscriptionState>,
    row: Option<&RawValue>,
    table_ok: bool,
) -> EditStatus {
    let Some(state) = state else {
        return if !table_ok || row.is_some() {
            EditStatus::Damaged
        } else {
            EditStatus::BaselineMissing
        };
    };
    let Some(r) = &state.record else {
        return if state.content_sha256.is_some() && state.content_sha256.as_deref() != eff_sha {
            EditStatus::Drift
        } else {
            EditStatus::BaselineMissing
        };
    };
    if validate_record(r, state, spec).is_err() {
        EditStatus::Damaged
    } else if eff_sha != Some(r.effective_sha256.as_str()) {
        EditStatus::Drift
    } else if r.trust_required {
        EditStatus::TrustRequired
    } else if r.candidate.is_some() {
        EditStatus::Conflict
    } else {
        EditStatus::Ready
    }
}

fn bound(
    dir: &Path,
    home: Option<&Path>,
    manifest: &ProfileManifest,
    target: &ResolvedProfile,
) -> Result<Option<SubscriptionSpec>> {
    let target_real = dunce::canonicalize(&target.path).ok();
    let mut found = None;
    for spec in &manifest.subscriptions {
        let Ok(other) = resolve_profile(dir, home, &spec.file) else {
            continue;
        };
        let same = other.state_key == target.state_key
            || other.path == target.path
            || (target_real.is_some() && dunce::canonicalize(&other.path).ok() == target_real);
        if !same {
            continue;
        }
        require(found.is_none() && other.state_key == target.state_key)?;
        found = Some(spec.clone());
    }
    Ok(found)
}

pub(crate) fn load_tables(dir: &Path, home: Option<&Path>) -> Result<StoreTables> {
    let manifest = read_manifest(dir)?;
    let mut specs = Vec::with_capacity(manifest.subscriptions.len());
    for spec in &manifest.subscriptions {
        if let Ok(resolved) = resolve_profile(dir, home, &spec.file) {
            let real = dunce::canonicalize(&resolved.path).ok();
            specs.push((resolved, real, spec.clone()));
        }
    }
    let states = if manifest.subscriptions.is_empty() {
        Some(Table::new())
    } else {
        read_state_table(dir).ok()
    };
    Ok(StoreTables {
        manifest,
        specs,
        states,
    })
}

pub(crate) fn snapshot_with(
    dir: &Path,
    home: Option<&Path>,
    tables: &StoreTables,
    file: &str,
) -> Result<Snapshot> {
    let target = resolve_profile(dir, home, file)?;
    let spec = tables.find_spec(&target)?;
    let limit = if spec.is_some() {
        MAX_LOCAL
    } else {
        usize::MAX
    };
    let effective = read_bytes(&target.path, limit)?;
    let row = if spec.is_some() {
        tables
            .states
            .as_ref()
            .and_then(|rows| rows.get(&target.state_key))
    } else {
        None
    };
    let state = row.and_then(|r| decode(r));
    let mut snap = Snapshot {
        file: target.display_file.clone(),
        revision: String::new(),
        spec,
        state,
        effective,
        manifest: tables.manifest.clone(),
        target,
        home: home.map(Path::to_owned),
        status: None,
    };
    if let Some(spec) = &snap.spec {
        let eff_sha = snap.effective.as_deref().map(sha256);
        let status = inspect(
            eff_sha.as_deref(),
            spec,
            snap.state.as_ref(),
            row.map(Box::as_ref),
            tables.states.is_some(),
        );
        let record_rev = snap.record().map_or("", |r| r.revision.as_str());
        let row_sha = row.map(|r| sha256(r.get().as_bytes()));
        snap.revision = sha256(&encode(&(
            record_rev,
            &snap.target.state_key,
            spec,
            row_sha,
            eff_sha,
        ))?);
        snap.status = Some(status);
    }
    Ok(snap)
}

pub(crate) fn snapshot(dir: &Path, home: Option<&Path>, file: &str) -> Result<Snapshot> {
    let tables = load_tables(dir, home)?;
    snapshot_with(dir, home, &tables, file)
}

pub(crate) fn migrate(snap: &Snapshot) -> Result<Record> {
    let spec = snap.spec.as_ref().ok_or_else(unavailable)?;
    let state = snap.state.as_ref().ok_or_else(unavailable)?;
    require(state.schema == 0 && state.record.is_none())?;
    let bytes = snap.effective.as_deref().ok_or_else(unavailable)?;
    require(bytes.len() <= 2 * MIB && state.content_sha256.as_ref() == Some(&sha256(bytes)))?;
    let raw = std::str::from_utf8(bytes).map_err(|_| unavailable())?;
    patch::parse(raw).map_err(|_| unavailable())?;
    Ok(Record::new(&spec.url, raw.to_owned()))
}

fn manifest_bytes(plan: &ProfileManifest) -> Result<Option<Vec<u8>>> {
    if plan == &ProfileManifest::default() {
        return Ok(None);
    }
    let mut bytes = serde_json::to_vec_pretty(plan).map_err(|_| unavailable())?;
    bytes.push(b'\n');
    require(bytes.len() <= MAX_MANIFEST)?;
    Ok(Some(bytes))
}

fn write_or_remove(path: &Path, data: Option<&[u8]>, private: bool) -> io::Result<()> {
    match data {
        Some(bytes) => write_atomic(path, bytes, private),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        },
    }
}

pub(crate) fn write_manifest(dir: &Path, next: &ProfileManifest) -> Result<()> {
    let current = read_manifest(dir)?;
    if current == *next {
        return Ok(());
    }
    let path = dir.join(PROFILES_FILE);
    let bytes = manifest_bytes(next)?;
    write_or_remove(&path, bytes.as_deref(), true).map_err(|e| {
        tracing::warn!(
            "failed to update profiles manifest {}: kind={:?} os={:?}",
            path.display(),
            e.kind(),
            e.raw_os_error()
        );
        unavailable()
    })
}

pub(crate) fn sensitive_warnings(dir: &Path) -> bool {
    // Redact config warnings if subscriptions are present or manifest cannot be parsed.
    !read_manifest(dir).is_ok_and(|m| m.subscriptions.is_empty())
}

pub(crate) fn commit(dir: &Path, expected: &Snapshot, plan: CommitPlan) -> Result<()> {
    let home = expected.home.as_deref();
    let target = resolve_profile(dir, home, &expected.file)?;
    require(target == expected.target)?;
    let next_spec = bound(dir, home, &plan.manifest, &target)?;
    require(expected.spec.is_some() || next_spec.is_some())?;
    require(plan.effective.as_ref().is_none_or(|e| e.len() <= MAX_LOCAL))?;

    let current_manifest = read_manifest(dir)?;
    if current_manifest != expected.manifest
        || bound(dir, home, &current_manifest, &target)? != expected.spec
    {
        return Err(stale());
    }
    let current_effective = read_bytes(&target.path, MAX_LOCAL)?;
    if current_effective != expected.effective {
        return Err(stale());
    }

    let states_path = dir.join(SUBSCRIPTIONS_STATE_FILE);
    let current_table = read_state_table(dir);
    let next_state_bytes = if next_spec.is_some() {
        let mut rows = current_table?;
        if expected.spec.is_some() {
            let current_state = rows.get(&target.state_key).and_then(|r| decode(r));
            if current_state != expected.state {
                return Err(stale());
            }
        }
        if expected.spec.is_some() && plan.state == expected.state {
            None
        } else {
            let mut state = plan.state.ok_or_else(unavailable)?;
            if state.record.is_some() {
                state.schema = VERSION;
            }
            let item = encode(&state)?;
            require(item.len() <= MAX_ITEM)?;
            rows.insert(
                target.state_key.clone(),
                serde_json::from_slice(&item).map_err(|_| unavailable())?,
            );
            let mut out = encode(&rows)?;
            out.push(b'\n');
            require(out.len() <= MAX_STATES && rows.len() <= 4096)?;
            Some(out)
        }
    } else {
        match current_table {
            Ok(mut rows) => {
                if rows.remove(&target.state_key).is_some() {
                    let mut out = encode(&rows)?;
                    out.push(b'\n');
                    require(out.len() <= MAX_STATES)?;
                    Some(out)
                } else {
                    None
                }
            }
            Err(_) => {
                tracing::warn!(
                    "leaving unreadable subscription state file {} untouched during unlink",
                    states_path.display()
                );
                None
            }
        }
    };

    let manifest_changed = plan.manifest != current_manifest;
    let next_manifest_bytes = if manifest_changed {
        Some(manifest_bytes(&plan.manifest)?)
    } else {
        None
    };
    let effective_changed = plan.effective != expected.effective;

    let manifest_path = dir.join(PROFILES_FILE);
    let mut wrote_any = false;
    let apply_write = |path: &Path, data: Option<&[u8]>, wrote: &mut bool| -> Result<()> {
        if let Err(e) = write_or_remove(path, data, true) {
            tracing::warn!(
                "config commit failed for {}: kind={:?} os={:?}",
                path.display(),
                e.kind(),
                e.raw_os_error()
            );
            return Err(if *wrote { unknown() } else { unavailable() });
        }
        *wrote = true;
        Ok(())
    };

    if next_spec.is_none() {
        // Unlink / delete: remove manifest subscription first, then clear state,
        // and never rewrite the effective file unless explicitly deleting it.
        if let Some(m) = next_manifest_bytes {
            apply_write(&manifest_path, m.as_deref(), &mut wrote_any)?;
        }
        if let Some(s) = next_state_bytes {
            apply_write(&states_path, Some(&s), &mut wrote_any)?;
        }
        if effective_changed {
            apply_write(&target.path, plan.effective.as_deref(), &mut wrote_any)?;
        }
    } else {
        // Bind / save / refresh: write effective file first, then state, then manifest.
        if effective_changed {
            apply_write(&target.path, plan.effective.as_deref(), &mut wrote_any)?;
        }
        if let Some(s) = next_state_bytes {
            apply_write(&states_path, Some(&s), &mut wrote_any)?;
        }
        if let Some(m) = next_manifest_bytes {
            apply_write(&manifest_path, m.as_deref(), &mut wrote_any)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Root(PathBuf);

    impl Root {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "ref-sub-store-{}",
                crate::util::random_hex(12)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn spec(file: &str) -> SubscriptionSpec {
        SubscriptionSpec {
            name: None,
            file: file.into(),
            url: "https://example.invalid/ref.json".into(),
            auto_update: false,
            interval_minutes: 60,
            update_on_startup: None,
        }
    }

    fn bind_file(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
        let snap = snapshot(dir, None, name)?;
        let mut manifest = snap.manifest.clone();
        manifest.subscriptions.push(spec(name));
        let raw = std::str::from_utf8(bytes).unwrap().to_owned();
        let state = SubscriptionState {
            schema: VERSION,
            record: Some(Record::new("https://example.invalid/ref.json", raw)),
            content_sha256: Some(sha256(bytes)),
            ..Default::default()
        };
        commit(
            dir,
            &snap,
            CommitPlan {
                manifest,
                state: Some(state),
                effective: Some(bytes.to_vec()),
            },
        )
    }

    #[test]
    fn legacy_single_row_migration_and_drift() {
        let root = Root::new();
        let body = br#"{"model":"p/a"}"#;
        fs::write(root.0.join("ref.json"), body).unwrap();
        let mut manifest = ProfileManifest::default();
        manifest.subscriptions.push(spec("ref.json"));
        write_manifest(&root.0, &manifest).unwrap();
        fs::write(
            root.0.join(SUBSCRIPTIONS_STATE_FILE),
            serde_json::to_vec(&serde_json::json!({
                "ref.json": {
                    "content_sha256": sha256(body),
                    "etag": "\"v1\""
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let matched = snapshot(&root.0, None, "ref.json").unwrap();
        assert_eq!(matched.status, Some(EditStatus::BaselineMissing));
        assert!(!matched.revision.is_empty());
        let migrated = migrate(&matched).unwrap();
        assert_eq!(migrated.base, r#"{"model":"p/a"}"#);

        // Modifying the local file turns a legacy rc.11 subscription into Drift,
        // never Damaged, and keeps a stable non-empty revision token.
        fs::write(root.0.join("ref.json"), br#"{"model":"p/local"}"#).unwrap();
        let drifted = snapshot(&root.0, None, "ref.json").unwrap();
        assert_eq!(drifted.status, Some(EditStatus::Drift));
        assert!(!drifted.revision.is_empty());
        assert_ne!(drifted.revision, matched.revision);
        assert!(migrate(&drifted).is_err());
    }

    #[test]
    fn unknown_entry_survives_other_commits() {
        let root = Root::new();
        fs::write(
            root.0.join(SUBSCRIPTIONS_STATE_FILE),
            br#"{"future.json":{"schema":99,"custom":{"keep":true}}}"#,
        )
        .unwrap();
        bind_file(&root.0, "ref.json", br#"{"a":1}"#).unwrap();
        let raw = fs::read_to_string(root.0.join(SUBSCRIPTIONS_STATE_FILE)).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["future.json"]["schema"], 99);
        assert_eq!(parsed["future.json"]["custom"]["keep"], true);
        assert!(parsed.get("ref.json").is_some());
    }

    #[test]
    fn damaged_state_table_is_not_overwritten_and_allows_unlink() {
        let root = Root::new();
        fs::write(root.0.join("ref.json"), br#"{"a":1}"#).unwrap();
        let mut manifest = ProfileManifest::default();
        manifest.subscriptions.push(spec("ref.json"));
        write_manifest(&root.0, &manifest).unwrap();
        let corrupt = b"{not-valid-json";
        fs::write(root.0.join(SUBSCRIPTIONS_STATE_FILE), corrupt).unwrap();

        let snap = snapshot(&root.0, None, "ref.json").unwrap();
        assert_eq!(snap.status, Some(EditStatus::Damaged));
        assert!(!snap.revision.is_empty());

        // Binding another file must not overwrite the corrupt table with an empty one.
        assert!(bind_file(&root.0, "other.json", br#"{"b":2}"#).is_err());
        assert_eq!(fs::read(root.0.join(SUBSCRIPTIONS_STATE_FILE)).unwrap(), corrupt);

        // Explicit unlink removes the subscription from profiles.json and leaves
        // both the effective file and corrupt state file untouched.
        let mut unlinked = snap.manifest.clone();
        unlinked.subscriptions.clear();
        commit(
            &root.0,
            &snap,
            CommitPlan {
                manifest: unlinked,
                state: None,
                effective: snap.effective.clone(),
            },
        )
        .unwrap();
        assert_eq!(fs::read(root.0.join("ref.json")).unwrap(), br#"{"a":1}"#);
        assert_eq!(fs::read(root.0.join(SUBSCRIPTIONS_STATE_FILE)).unwrap(), corrupt);
        assert!(snapshot(&root.0, None, "ref.json").unwrap().spec.is_none());
    }

    #[test]
    fn stale_commit_rejected_and_leftover_row_allows_rebind() {
        let root = Root::new();
        bind_file(&root.0, "ref.json", br#"{"a":1}"#).unwrap();
        let snap = snapshot(&root.0, None, "ref.json").unwrap();
        assert_eq!(snap.status, Some(EditStatus::Ready));

        // External edit makes the earlier snapshot stale.
        fs::write(root.0.join("ref.json"), br#"{"a":2}"#).unwrap();
        let err = commit(
            &root.0,
            &snap,
            CommitPlan {
                manifest: snap.manifest.clone(),
                state: snap.state.clone(),
                effective: Some(br#"{"a":3}"#.to_vec()),
            },
        )
        .unwrap_err();
        assert_eq!(err.code, Some(ERR_CONFIG_STALE));

        // A leftover state row after unsubscribing must not block explicit re-binding.
        write_manifest(&root.0, &ProfileManifest::default()).unwrap();
        bind_file(&root.0, "ref.json", br#"{"a":4}"#).unwrap();
        let rebound = snapshot(&root.0, None, "ref.json").unwrap();
        assert_eq!(rebound.status, Some(EditStatus::Ready));
        assert_eq!(rebound.effective.as_deref(), Some(br#"{"a":4}"#.as_slice()));
    }

    #[test]
    fn load_tables_skips_state_file_when_unsubscribed() {
        let root = Root::new();
        fs::write(root.0.join("ref.json"), br#"{"a":1}"#).unwrap();
        fs::write(root.0.join(SUBSCRIPTIONS_STATE_FILE), b"{corrupt").unwrap();
        let tables = load_tables(&root.0, None).unwrap();
        let snap = snapshot_with(&root.0, None, &tables, "ref.json").unwrap();
        assert!(snap.spec.is_none());
        assert_eq!(snap.effective.as_deref(), Some(br#"{"a":1}"#.as_slice()));
    }

    #[test]
    fn unlink_does_not_rewrite_effective_file() {
        let root = Root::new();
        bind_file(&root.0, "ref.json", br#"{"a":1}"#).unwrap();
        let path = root.0.join("ref.json");
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms).unwrap();

        let snap = snapshot(&root.0, None, "ref.json").unwrap();
        let mut manifest = snap.manifest.clone();
        manifest.subscriptions.clear();
        let res = commit(
            &root.0,
            &snap,
            CommitPlan {
                manifest,
                state: None,
                effective: snap.effective.clone(),
            },
        );

        let mut restore = fs::metadata(&path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        restore.set_readonly(false);
        let _ = fs::set_permissions(&path, restore);

        res.unwrap();
        assert!(snapshot(&root.0, None, "ref.json").unwrap().spec.is_none());
    }
}
